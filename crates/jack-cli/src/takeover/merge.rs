//! `takeover merge` — the re-takeover (#793).
//!
//! A first `takeover config` copies the source's items and adopts them. This verb answers the NEXT
//! question: the operator kept working in the source session and edited those agents and skills —
//! what now? Before #793 an existing file was `exists, kept`, so every newer source edit was
//! silently left behind, and `--force` replaced the whole file, so every Jack-side edit (the runtime
//! block, the branch rules, the local fixes) was lost. Neither is a takeover; one drops the
//! operator's work, the other drops Jack's.
//!
//! So this is a **3-way merge**, and the operator's rulings shape it (issue #793):
//!
//! 1. **Content, not names or bytes.** The delta is computed per markdown SECTION against the
//!    pristine copy the last import stored. Identical content is `skip`; an identical NAME carrying
//!    new content is still new content; a filename match is never "already current".
//! 2. **The source session is evidence.** When the operator names a session, its own recent turns are
//!    handed to the resolver as the statement of intent behind the delta.
//! 3. **Every source layer.** Both config directory names under the project, and a skill from
//!    `skills/` AND from `libraries/<name>/SKILL.md` — all landing at their plugin path.
//! 4. **Additive by default.** Nothing Jack-side is dropped. A source REMOVAL is reported for
//!    per-item approval and never applied.
//! 5. **Never a parallel copy.** The run edits the project's `.jack/plugin/` when it has one and
//!    refuses rather than inventing a second set of files somewhere nothing reads.
//!
//! ## The stages, and who decides each
//!
//! | # | Stage | Decided by |
//! |---|---|---|
//! | 0 | preconditions — a project plugin must exist | code |
//! | 1 | detect: source-new / source-changed / jack-changed / both-changed / deleted | code |
//! | 2 | 3-way merge, additive | code, then the resolver for what code cannot place |
//! | 3 | **ADOPT** every merged and new item, then validate it | code (normative) |
//! | 4 | review: the rows, the merge diff and the adoption diff | code renders, a human picks |
//! | 5 | apply, after a snapshot | code |
//! | 6 | import the session — last, so the conversation lands on the merged items | code |
//! | 7 | store the new pristine base | code |
//!
//! A clean hunk never reaches a model. Only a section both sides rewrote is a **conflict**, and only
//! a conflict reaches a [`Resolver`]: it answers *which section, what text, why*, is told to preserve
//! Jack-only blocks, and its answer is applied only where the section still exists. A section it does
//! not answer stays unapplied and reported — additive, and never a guess.
//!
//! Stages 0-4 are pure and CI-testable: no write, no model, no prompt. Stage 4's accept/reject is a
//! flag in the CLI ([`Accept`]) because the pipeline must run headless there; the in-session surface
//! passes the same value from its picker.
//!
//! ## Adopt is a stage, not a side effect
//!
//! Adoption runs on every merged and new item and is then VALIDATED: the frontmatter parses, every
//! `tools:` name exists, no source-only path survives. The review prints the adoption diff beside the
//! merge diff, so the operator sees exactly what Jack's own rules changed before agreeing to it.
//!
//! ## The flag
//!
//! `JACK_TAKEOVER_AGENTIC` gates the WRITE and is **on by default** (#824); an explicit falsy value
//! opts out. Off, the verb still plans — `--dry-run` prints the whole report and exits 0 — and a
//! real run refuses naming the flag, so a merge is never a silent replacement for `config`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::takeover::adopt;
use crate::takeover::config_import;
use crate::takeover::ident;
use crate::takeover::session;
use crate::takeover::source;

/// Jack's knob for this verb (`JACK_TAKEOVER_AGENTIC`), **default on**.
pub const AGENTIC_KEYS: &[&str] = &["JACK_TAKEOVER_AGENTIC"];

/// The pristine base's directory, beside the plugin under `<project>/.jack` (stage 7).
///
/// Held OUTSIDE the plugin: the plugin tree is what Jack loads, and a `base/` inside it would be
/// served as payload to the skill and agent readers.
pub const BASE_DIR: &str = "import-base";

/// Whether the write is armed in this process.
#[must_use]
pub fn armed() -> bool {
    armed_from(jack_config::env_first_set)
}

/// The pure core of [`armed`], so no test mutates the process environment.
///
/// The default is ON: an explicit falsy spelling is the opt-out, and an unset, empty or unrecognised
/// value stays on.
#[must_use]
pub fn armed_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    // #824: default ON, so an explicit falsy spelling is the opt-out. An unset, empty or
    // unrecognised value stays on.
    !get(AGENTIC_KEYS)
        .map(|value| value.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// What stage 1 found for one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finding {
    /// Already the same content: nothing to port.
    Current,
    /// Not in the base and not on disk — a new source item.
    SourceNew,
    /// Only the source's content moved.
    SourceChanged,
    /// Only Jack's content moved.
    JackChanged,
    /// Both moved, in different sections or the same one.
    BothChanged,
    /// The source has it, Jack adopted it once, Jack's copy is gone — re-added (additive).
    DeletedInJack,
}

impl Finding {
    /// The word the review prints for this finding.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Current => "already current",
            Self::SourceNew => "new in the source",
            Self::SourceChanged => "changed in the source",
            Self::JackChanged => "changed only in Jack",
            Self::BothChanged => "changed on both sides",
            Self::DeletedInJack => "deleted in Jack, still in the source",
        }
    }
}

/// What the run does about an item — the review's action column, and the only thing that writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// A new item.
    New,
    /// The source's change was ported.
    Updated,
    /// Both sides moved and every hunk placed without ambiguity.
    Merged,
    /// A conflict the resolver placed.
    ConflictResolved,
    /// Nothing to do: the content already agrees, or only Jack moved.
    Skipped,
    /// Held back: invalid, unresolved, or refused by `--accept`.
    Kept,
}

impl Outcome {
    /// The word the review prints, in the run's tense.
    #[must_use]
    pub fn label(self, dry_run: bool) -> &'static str {
        match (self, dry_run) {
            (Self::New, true) => "would create",
            (Self::New, false) => "created",
            (Self::Updated, true) => "would update",
            (Self::Updated, false) => "updated",
            (Self::Merged, true) => "would merge",
            (Self::Merged, false) => "merged",
            (Self::ConflictResolved, true) => "would resolve",
            (Self::ConflictResolved, false) => "resolved",
            (Self::Skipped, _) => "skip",
            (Self::Kept, _) => "kept",
        }
    }

    /// Whether this outcome writes.
    #[must_use]
    pub fn writes(self) -> bool {
        matches!(
            self,
            Self::New | Self::Updated | Self::Merged | Self::ConflictResolved
        )
    }
}

/// One section both sides rewrote (stage 2 → a [`Resolver`]).
///
/// The three texts are read by [`LiveResolver`], which is gated with the transport, so a
/// default-feature build has the struct but no reader for them.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
pub struct Conflict {
    /// The `## ` heading, or `""` for the frontmatter preamble.
    pub unit: String,
    /// The base text of the section.
    pub base: String,
    /// Jack's text.
    pub ours: String,
    /// The source's text.
    pub theirs: String,
}

/// A resolver's answer for one conflict.
#[derive(Debug, Clone)]
pub struct Resolution {
    /// The section it resolved, echoing [`Conflict::unit`].
    pub unit: String,
    /// The text the merged document should carry for that section.
    pub text: String,
    /// Why — one line, printed.
    pub why: String,
}

/// What a resolver is given.
#[derive(Debug, Clone)]
pub struct ConflictRequest {
    /// The item's name, so an answer can be matched back.
    pub name: String,
    /// The source session's evidence, when the operator named one (ruling 2).
    #[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
    pub evidence: Option<String>,
    /// The hunks to place.
    pub conflicts: Vec<Conflict>,
}

/// Something that can place a conflict hunk.
///
/// A trait, so the whole conflict path is testable with a stub offline and so "no model is
/// reachable" is an ordinary value rather than a branch inside the pipeline.
pub trait Resolver {
    /// Place every conflict of `request`.
    ///
    /// # Errors
    ///
    /// A message when the resolver cannot answer at all; the pipeline then leaves every hunk of that
    /// item unapplied, which is the additive failure and not a loss.
    fn resolve(&self, request: &ConflictRequest) -> Result<Vec<Resolution>, String>;
}

/// No resolver: every conflict stays unapplied and reported.
pub struct NoResolver;

impl Resolver for NoResolver {
    fn resolve(&self, request: &ConflictRequest) -> Result<Vec<Resolution>, String> {
        Err(format!(
            "no resolver is armed ({} conflict hunk(s) in {})",
            request.conflicts.len(),
            request.name
        ))
    }
}

/// What adoption changed in one item, and whether the result is still a valid item.
#[derive(Debug, Default, Clone)]
pub struct Adoption {
    /// The diff adoption made. Empty when it changed nothing.
    pub diff: String,
    /// Why the adopted item failed validation — empty when it passed.
    pub invalid: Vec<String>,
}

impl Adoption {
    /// Whether the item passed validation.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.invalid.is_empty()
    }
}

/// One item's whole plan.
#[derive(Debug, Clone)]
pub struct ItemPlan {
    /// `agent` or `skill`.
    pub category: &'static str,
    /// The item's name — an agent's stem, a skill's directory.
    pub name: String,
    /// The path relative to the plugin root: `agents/x.md`, `skills/y/SKILL.md`.
    pub rel: PathBuf,
    /// Stage 1.
    pub finding: Finding,
    /// What the run does.
    pub outcome: Outcome,
    /// Why the item is `Kept`, when it is.
    pub held: Option<String>,
    /// The bytes to write, when the outcome writes.
    pub merged: Option<String>,
    /// The bytes to store as the next pristine base — the source's text for everything the merge did
    /// not report, so the next run is stable.
    pub base_text: String,
    /// The merge diff `ours → merged`: what the source proposes.
    pub merge_diff: String,
    /// Stage 3.
    pub adoption: Adoption,
    /// The resolver's answers, as applied.
    pub resolutions: Vec<Resolution>,
    /// Sections the source dropped.
    pub removals: Vec<String>,
    /// Sections left unapplied.
    pub unresolved: Vec<String>,
}

impl ItemPlan {
    /// The review block: the action row, then both diffs, the reasons and the warnings.
    ///
    /// Merge first and adoption second, always in that order: the merge is what the SOURCE proposes
    /// and the adoption is what Jack's own rules then make of it, so the second is judged in light of
    /// the first.
    #[must_use]
    pub fn review(&self, dry_run: bool) -> Vec<String> {
        let mut out = vec![format!(
            "{:<7} {:<13} {:<24} {}",
            self.category,
            self.outcome.label(dry_run),
            self.name,
            self.rel.display()
        )];
        if let Some(held) = &self.held {
            out.push(format!("    held ({}): {held}", self.finding.label()));
        }
        for resolution in &self.resolutions {
            out.push(format!(
                "    resolved {}: {}",
                resolution.unit, resolution.why
            ));
        }
        for unit in &self.unresolved {
            out.push(format!(
                "    UNAPPLIED conflict in {} — kept as Jack has it",
                if unit.is_empty() {
                    "<frontmatter>"
                } else {
                    unit
                }
            ));
        }
        for unit in &self.removals {
            out.push(format!(
                "    removed in the source: {} (kept — add it back by hand or approve later)",
                if unit.is_empty() {
                    "<frontmatter>"
                } else {
                    unit
                }
            ));
        }
        if !self.merge_diff.trim().is_empty() {
            out.extend(prefixed("    merge", &self.merge_diff));
        }
        if !self.adoption.diff.trim().is_empty() {
            out.extend(prefixed("    adopt", &self.adoption.diff));
        }
        for reason in &self.adoption.invalid {
            out.push(format!("    ADOPTION INVALID: {reason}"));
        }
        out
    }
}

/// Tag each line of a diff with its stage, so the two diffs never blur together.
fn prefixed(tag: &str, diff: &str) -> Vec<String> {
    diff.lines().map(|line| format!("{tag} {line}")).collect()
}

/// The whole plan of one run.
#[derive(Debug, Default)]
pub struct Plan {
    /// Every item, in walk order.
    pub items: Vec<ItemPlan>,
    /// Prose: the base in use, the evidence chosen, the plugin written.
    pub notes: Vec<String>,
    /// The plugin root the run edits.
    pub plugin: PathBuf,
}

impl Plan {
    /// Every row and every review block, in walk order.
    ///
    /// `--accept none` still lists everything: the plan is what the operator is choosing FROM, so a
    /// name missing from the report is a choice they cannot make.
    #[must_use]
    pub fn render(&self, dry_run: bool) -> Vec<String> {
        let mut out = Vec::new();
        for note in &self.notes {
            out.push(format!("note: {note}"));
        }
        out.push(format!("plugin: {}", self.plugin.display()));
        for item in &self.items {
            out.extend(item.review(dry_run));
        }
        out
    }

    /// The counts line a script reads.
    #[must_use]
    pub fn summary(&self) -> String {
        let count = |o: Outcome| self.items.iter().filter(|i| i.outcome == o).count();
        format!(
            "{} create, {} update, {} merge, {} resolve, {} skip, {} kept",
            count(Outcome::New),
            count(Outcome::Updated),
            count(Outcome::Merged),
            count(Outcome::ConflictResolved),
            count(Outcome::Skipped),
            count(Outcome::Kept)
        )
    }
}

/// One source item, before anything is compared.
struct Found {
    category: &'static str,
    /// The file to read — a skill's `SKILL.md`, an agent's `.md`.
    path: PathBuf,
    /// The item's path relative to the plugin root.
    rel: PathBuf,
    name: String,
    /// The layer that holds it, for the §6 path rewrite.
    root: PathBuf,
}

/// Split a document into mergeable sections.
///
/// A section is a `## ` heading plus its body; everything before the first heading — the
/// frontmatter, and any leading prose — is the `""` unit. That unit is special in [`merge_units`]: it
/// is never removed and its absence is never a removal, because the frontmatter is where the tool
/// list lives and losing it would be the `--force` bug again.
///
/// This is the unit the whole additive rule is expressed in, so it is pinned by the tests.
fn units(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![(String::new(), String::new())];
    for line in text.split_inclusive('\n') {
        if line.starts_with("## ") {
            out.push((line.trim_end().to_string(), line.to_string()));
        } else if let Some(last) = out.last_mut() {
            last.1.push_str(line);
        }
    }
    out
}

/// The text of `key`'s `nth` (0-based) section in `units`.
///
/// Position, not just the key: a repeated heading is a shape the source itself can have, and a
/// key-only lookup answers with the FIRST entry every time, so the second `## Keep` would be
/// compared against the first one's body and re-derived from it.
fn unit_nth<'a>(units: &'a [(String, String)], key: &str, nth: usize) -> Option<&'a str> {
    units
        .iter()
        .filter(|(k, _)| k == key)
        .nth(nth)
        .map(|(_, text)| text.as_str())
}

/// The text of `key`'s first section — for callers outside the merge loop, where a document with a
/// repeated heading is not the case in hand.
fn unit_of<'a>(units: &'a [(String, String)], key: &str) -> Option<&'a str> {
    unit_nth(units, key, 0)
}

/// Whether two section bodies say the same thing.
///
/// Trailing blank lines are SEPARATORS, not content: `units` folds the blank line before the next
/// heading into the section above it, so appending a section to a document (`…old\n` + `\n## Next`)
/// makes that body look edited. Comparing the tails would call every append a Jack-side edit and
/// turn a clean port into a conflict.
fn same(a: &str, b: &str) -> bool {
    a.trim_end() == b.trim_end()
}

/// REPLACE `key`'s body with `text` — the clean carry-over of a section only the source moved.
///
/// Replacing, not appending, is the whole point: the heading line is part of the unit's text, so
/// appending a ported section onto the one already there would write the heading twice
/// (`## Jack keeps this\nJack's own block\n## Jack keeps this\nJack's own block\n`). That also made
/// every re-run grow the file instead of converging, so the no-op was lost (#793).
///
/// A repeated heading in `out` collides on the first entry; that is the one the port is for.
fn push_unit(out: &mut [(String, String)], key: &str, nth: usize, text: &str) {
    if let Some(entry) = out.iter_mut().filter(|(k, _)| k == key).nth(nth) {
        entry.1 = text.to_string();
    }
}

/// A line diff: `-` for `old`, `+` for `new`, ` ` for shared.
///
/// Deliberately a plain longest-common-subsequence, then the remaining lines as changes. The merge
/// itself works on sections, not on these lines — the diff exists to be READ in the review.
#[must_use]
pub fn diff(old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut lcs = vec![vec![0usize; new_lines.len() + 1]; old_lines.len() + 1];
    for i in (0..old_lines.len()).rev() {
        for j in (0..new_lines.len()).rev() {
            lcs[i][j] = if old_lines[i] == new_lines[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0usize, 0usize, Vec::new());
    while i < old_lines.len() && j < new_lines.len() {
        if old_lines[i] == new_lines[j] {
            out.push(format!(" {}", old_lines[i]));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            out.push(format!("-{}", old_lines[i]));
            i += 1;
        } else {
            out.push(format!("+{}", new_lines[j]));
            j += 1;
        }
    }
    out.extend(old_lines[i..].iter().map(|l| format!("-{l}")));
    out.extend(new_lines[j..].iter().map(|l| format!("+{l}")));
    out.join("\n")
}

/// The source layers of one project, in scan order (ruling 3).
///
/// Both names, official first. The second is where the newer edits were and is the layer the first
/// import pass missed entirely.
#[must_use]
pub fn source_layers(project: &Path) -> Vec<PathBuf> {
    ident::SOURCE_CONFIG_DIR_NAMES
        .iter()
        .map(|name| project.join(name))
        .filter(|dir| source::is_readable_dir(dir))
        .collect()
}

/// Every source item across every layer (stage 1's walk).
///
/// `libraries/<name>/SKILL.md` is a skill mapped to the plugin's `skills/<name>` — the same mapping
/// adoption's library repair makes, which is why an edited library now reaches the skill that repair
/// created from it (ruling 3).
fn walk(layers: &[PathBuf]) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for layer in layers {
        for path in source::entries(&layer.join(adopt::AGENTS_DIR)) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
                out.push(Found {
                    category: "agent",
                    path: path.clone(),
                    rel: PathBuf::from(adopt::AGENTS_DIR).join(name),
                    name: name.trim_end_matches(".md").to_string(),
                    root: layer.clone(),
                });
            }
        }
        for path in source::entries(&layer.join(adopt::SKILLS_DIR)) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if path.is_dir() && path.join("SKILL.md").is_file() {
                out.push(Found {
                    category: "skill",
                    path: path.join("SKILL.md"),
                    rel: PathBuf::from(adopt::SKILLS_DIR).join(name).join("SKILL.md"),
                    name: name.to_string(),
                    root: layer.clone(),
                });
            }
        }
        for library in adopt::libraries(layer) {
            out.push(Found {
                category: "skill",
                path: library.path.join("SKILL.md"),
                rel: PathBuf::from(adopt::SKILLS_DIR)
                    .join(&library.name)
                    .join("SKILL.md"),
                name: library.name.clone(),
                root: layer.clone(),
            });
        }
    }
    out
}

/// The base to store after a run (stage 7): a faithful copy of what the SOURCE now says.
///
/// The base is Jack's memory of the source, so the next run compares like with like. Keeping it
/// faithful needs three rules, and each is why this is not a plain copy of the merged document:
///
/// * **A section the source dropped leaves the base.** Otherwise the removal re-reports on every run
///   for ever. It still STAYS in Jack's file — dropping it from the base is not dropping it from the
///   item, which is the whole additive rule.
/// * **A section Jack alone owns never enters the base.** It would read as a source removal next run.
/// * **An unresolvable section keeps the OLD base text.** A conflict that folded Jack's answer into
///   the base would read as a clean port next run and silently overwrite the very text the report
///   promised to keep.
///
/// `theirs` is the ADOPTED source text, so the runtime block and facts injection are not re-reported
/// as source edits; it is also already §6-rewritten, so a path change does not re-detect either.
#[must_use]
pub fn reconcile(
    old_base: Option<&str>,
    theirs: &str,
    merged: &str,
    still_open: &[String],
) -> String {
    let old = old_base.map(units).unwrap_or_default();
    let theirs_units = units(theirs);
    let mut base = units(merged);
    base.retain_mut(|(key, text)| {
        // The frontmatter unit always stays: it carries the name and the tool list, and its absence
        // is never a removal.
        if key.is_empty() {
            return true;
        }
        if still_open.iter().any(|k| k.as_str() == key.as_str()) {
            *text = unit_of(&old, key.as_str())
                .or_else(|| unit_of(&theirs_units, key.as_str()))
                .unwrap_or_default()
                .to_string();
            return true;
        }
        // The base records what the SOURCE says, not what the merged item came out as. The two
        // differ by the blank line the merge keeps between Jack's sections: storing the merged text
        // makes the next run see `base` and `theirs` differ, call it a source edit, and rewrite the
        // item to the source's exact bytes — so run 2 is not the no-op run 1 promised (#793).
        match unit_of(&theirs_units, key.as_str()) {
            Some(source_text) => {
                *text = source_text.to_string();
                true
            }
            // Never the source's: it leaves the base, or it would read as a source removal.
            None => false,
        }
    });
    base.into_iter().map(|(_, text)| text).collect()
}

/// Where the base copy of `rel` lives under the base root.
#[must_use]
pub fn base_path(base_root: &Path, rel: &Path) -> PathBuf {
    base_root.join(rel)
}

/// A merge's result, before a resolver is asked anything.
struct Merged {
    text: String,
    conflicts: Vec<Conflict>,
    removals: Vec<String>,
}

/// Three-way merge of one item, additive (stage 2).
///
/// The rules, and why each is the additive one:
///
/// * a section the source did not move keeps JACK's text — the whole ruling, in one line;
/// * a section the source moved ports cleanly unless Jack moved it too;
/// * a section only Jack has is kept, whatever the source does;
/// * a section the source dropped is REPORTED, never removed;
/// * a section both rewrote is a [`Conflict`] — the resolver's, and if it declines, Jack's text stays.
fn merge_units(base: Option<&str>, ours: Option<&str>, theirs: &str) -> Merged {
    let theirs_units = units(theirs);
    let ours_units = ours.map(units).unwrap_or_default();
    let base_units = base.map(units).unwrap_or_default();

    let mut out: Vec<(String, String)> = ours_units.clone();
    if out.is_empty() {
        out.push((String::new(), String::new()));
    }
    let mut conflicts: Vec<Conflict> = Vec::new();
    let mut removals: Vec<String> = Vec::new();

    // How many times each key has already been seen, so the nth occurrence is compared with the
    // nth occurrence rather than with the first.
    let mut seen: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (key, theirs_text) in &theirs_units {
        let nth = seen.entry(key.as_str()).or_insert(0);
        let here = *nth;
        *nth += 1;
        let base_text = unit_nth(&base_units, key, here);
        let ours_text = unit_nth(&ours_units, key, here);
        match (base_text, ours_text) {
            // New in the source: port it, unless Jack already has that heading.
            (None, None) => {
                if key.is_empty() {
                    out[0].1 = theirs_text.clone();
                } else if !out.iter().any(|(k, _)| k == key) {
                    out.push((key.clone(), theirs_text.clone()));
                }
            }
            // Jack dropped a section the source still has: additive, so put it back.
            (Some(_), None) => out.push((key.clone(), theirs_text.clone())),
            // No base at all (a tree imported before bases were kept) and Jack has the section: the
            // source is the only reference there is, so a differing body is a conflict against an
            // empty base rather than a silent overwrite.
            (None, Some(ours_text)) => {
                if !same(ours_text, theirs_text) {
                    conflicts.push(Conflict {
                        unit: key.clone(),
                        base: String::new(),
                        ours: ours_text.to_string(),
                        theirs: theirs_text.clone(),
                    });
                }
            }
            (Some(base_text), Some(ours_text)) => {
                let source_moved = !same(base_text, theirs_text);
                if !source_moved || same(ours_text, theirs_text) {
                    continue;
                }
                if same(ours_text, base_text) {
                    // Only the source moved: the clean port.
                    push_unit(&mut out, key, here, theirs_text);
                    continue;
                }
                // Both moved, differently: Jack's text stays in place and the hunk is a conflict.
                conflicts.push(Conflict {
                    unit: key.clone(),
                    base: base_text.to_string(),
                    ours: ours_text.to_string(),
                    theirs: theirs_text.clone(),
                });
            }
        }
    }

    // Sections the source no longer carries, and Jack still does. Reported, never removed.
    for (key, _) in &base_units {
        if key.is_empty() || theirs_units.iter().any(|(k, _)| k == key) {
            continue;
        }
        if ours_units.iter().any(|(k, _)| k == key) {
            removals.push(key.clone());
        }
    }

    Merged {
        text: out.into_iter().map(|(_, text)| text).collect(),
        conflicts,
        removals,
    }
}

/// Apply a resolver's answers, and collect the sections it did not answer.
///
/// An answer naming a section the document lacks is DROPPED into `unresolved` with no new heading: a
/// resolution that invents one would change the document's shape silently.
fn apply_resolutions(
    text: &str,
    resolutions: &[Resolution],
    unresolved: &mut Vec<String>,
) -> (String, Vec<Resolution>) {
    let mut doc = units(text);
    let mut applied = Vec::new();
    for resolution in resolutions {
        let Some(entry) = doc.iter_mut().find(|(k, _)| *k == resolution.unit) else {
            unresolved.push(resolution.unit.clone());
            continue;
        };
        entry.1 = resolution.text.clone();
        applied.push(resolution.clone());
    }
    (doc.into_iter().map(|(_, text)| text).collect(), applied)
}

/// Why `text` is not a valid Jack item, empty when it is (stage 3's audit).
///
/// The three checks the operator named: the frontmatter parses, every `tools:` name exists, no
/// source-only path survives. An imported agent carrying a tool from a server Jack has not configured
/// does not work, and a silent pass would ship it.
///
/// `layer_root` is the LAYER the item came from, not the install root: the merged text has already had
/// §6's rewrite applied toward the plugin, so only a path to this item's own layer is a leftover.
#[must_use]
pub fn validate(text: &str, layer_root: &Path, configured: &BTreeSet<String>) -> Vec<String> {
    let mut faults = Vec::new();
    if text.starts_with("---") {
        match text.match_indices("\n---").next() {
            None => faults.push("frontmatter is not closed".to_string()),
            Some(_) if !text.contains("\nname:") => {
                faults.push("frontmatter carries no `name:`".to_string());
            }
            Some(_) => {}
        }
    }
    for line in text
        .lines()
        .filter(|l| l.trim_start().starts_with("tools:"))
    {
        for tool in line
            .trim_start()
            .trim_start_matches("tools:")
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            if let Some(server) = adopt::mcp_server_of(tool) {
                if !configured.contains(server) {
                    faults.push(format!(
                        "tool {tool} names server {server}, which is not configured"
                    ));
                }
            }
        }
    }
    let root = layer_root.to_string_lossy();
    if !root.is_empty() && text.contains(root.as_ref()) {
        faults.push(format!("a source path survives ({root})"));
    }
    faults
}

/// Copy `src` into `dest`, recursively.
fn copy_tree(src: &Path, dest: &Path) -> Result<(), String> {
    if !src.is_dir() {
        return Ok(());
    }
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

/// Snapshot the plugin before the first write (stage 5).
///
/// The manifest is written LAST, so an interrupted snapshot is never offered as a rollback target.
///
/// # Errors
///
/// A message when the tree cannot be read or written.
pub fn snapshot(project: &Path, plugin: &Path) -> Result<PathBuf, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dir = project
        .join(jack_config::PROJECT_SETTINGS_DIR)
        .join(format!("merge-snapshot-{stamp}"));
    copy_tree(plugin, &dir.join(adopt::PLUGIN_DIR))?;
    // The BASE is part of the undo. Restoring only the plugin would leave a base that has already
    // advanced past the source, so the next run would read every just-reverted source edit as
    // "changed only in Jack" and skip it — the merge would look applied while the files said
    // otherwise. Absent on a first run, and genuinely absent is not a failure.
    let base = project
        .join(jack_config::PROJECT_SETTINGS_DIR)
        .join(BASE_DIR);
    if base.is_dir() {
        copy_tree(&base, &dir.join(BASE_DIR))?;
    }
    fs::write(dir.join("MANIFEST"), plugin.to_string_lossy().as_bytes())
        .map_err(|e| format!("write {}: {e}", dir.join("MANIFEST").display()))?;
    Ok(dir)
}

/// The newest complete snapshot under `project` (rollback's input).
#[must_use]
pub fn newest_snapshot(project: &Path) -> Option<PathBuf> {
    source::entries(&project.join(jack_config::PROJECT_SETTINGS_DIR))
        .into_iter()
        .rfind(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("merge-snapshot-") && p.join("MANIFEST").is_file())
        })
}

/// Restore `snapshot` over the plugin its manifest names (one step).
///
/// The manifest carries the plugin path from snapshot time, so a rollback lands where the merge wrote
/// rather than wherever the operator happens to be standing.
///
/// # Errors
///
/// A message when the snapshot is unreadable or the restore fails.
pub fn rollback(snapshot: &Path) -> Result<PathBuf, String> {
    let manifest = snapshot.join("MANIFEST");
    let plugin =
        fs::read_to_string(&manifest).map_err(|e| format!("read {}: {e}", manifest.display()))?;
    let plugin = PathBuf::from(plugin.trim());
    if plugin.as_os_str().is_empty() {
        return Err(format!("{} names no plugin root", snapshot.display()));
    }
    // Empty the targets first: a file the merge CREATED would otherwise survive a rollback and the
    // undo would only be half one. The snapshot is a full copy of both, so nothing is lost by it.
    let _ = fs::remove_dir_all(&plugin);
    copy_tree(&snapshot.join(adopt::PLUGIN_DIR), &plugin)?;
    // The base belongs to the same point in time; restoring it keeps the next run's comparison
    // honest. A snapshot taken before any base existed carries none, and that absence is the state.
    let project = plugin
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| format!("{} is not under a project", plugin.display()))?;
    let base = project
        .join(jack_config::PROJECT_SETTINGS_DIR)
        .join(BASE_DIR);
    let kept = snapshot.join(BASE_DIR);
    let _ = fs::remove_dir_all(&base);
    if kept.is_dir() {
        copy_tree(&kept, &base)?;
    }
    Ok(plugin)
}

/// The `--accept` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accept {
    /// Every item.
    All,
    /// Nothing.
    None,
    /// Only these names.
    Only(Vec<String>),
}

impl Accept {
    /// Parse the flag.
    ///
    /// # Errors
    ///
    /// A message naming the accepted spellings.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "all" => Ok(Self::All),
            "none" => Ok(Self::None),
            "" => Err("--accept takes `all`, `none` or comma-separated names".to_string()),
            other => Ok(Self::Only(
                other.split(',').map(|n| n.trim().to_string()).collect(),
            )),
        }
    }

    /// Whether `name` may be applied.
    #[must_use]
    pub fn allows(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Only(names) => names.iter().any(|n| n == name),
        }
    }
}

/// What the pipeline's caller supplies.
pub struct Stage<'a> {
    /// The repository.
    pub project: &'a Path,
    /// Jack's config home, for the tool audit.
    pub jack_home: &'a Path,
    /// The resolver for conflict hunks.
    pub resolver: &'a dyn Resolver,
    /// The session whose edits are the evidence, if one was named.
    pub evidence: Option<&'a str>,
    /// Which items the operator accepted.
    pub accept: &'a Accept,
}

/// The project's plugin root, or a refusal when it has none (ruling 5).
///
/// A missing plugin is a REFUSAL, not an invitation to write `.jack/agents/`: an earlier
/// `config --dry-run` would put a second set of files there, and two sets answering to one name is
/// the defect the ruling exists to stop.
///
/// # Errors
///
/// The refusal message.
pub fn require_plugin(project: &Path) -> Result<PathBuf, String> {
    let plugin = project
        .join(jack_config::PROJECT_SETTINGS_DIR)
        .join(adopt::PLUGIN_DIR);
    if plugin.is_dir() {
        return Ok(plugin);
    }
    Err(format!(
        "{} has no adopted plugin — run `jack takeover config` first. The merge updates THAT tree \
         rather than starting a second set under {}/{}, which nothing would read",
        project.display(),
        jack_config::PROJECT_SETTINGS_DIR,
        adopt::AGENTS_DIR
    ))
}

/// Give `plugin` a manifest when it has none, so the loader can read what the merge lands.
///
/// `.jack/plugin/` written by the library repair carries no manifest, so bytes merged into it would
/// sit where nothing reads them. Written only when absent and only on a real run, and named in the
/// notes either way so the operator is never surprised by a new file.
///
/// # Errors
///
/// A message when the manifest cannot be written.
pub fn ensure_manifest(
    plugin: &Path,
    dry_run: bool,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let manifest = plugin
        .join(crate::plugin_ident::MANIFEST_DIR)
        .join(crate::plugin_ident::PLUGIN_FILE);
    if manifest.is_file() {
        return Ok(());
    }
    if !dry_run {
        let dir = plugin.join(crate::plugin_ident::MANIFEST_DIR);
        fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        fs::write(&manifest, r#"{"name":"project","version":"0.0.0"}"#)
            .map_err(|e| format!("write {}: {e}", manifest.display()))?;
    }
    notes.push(format!(
        "wrote {} — a plugin root needs a manifest for the loader to read the merged items",
        manifest.display()
    ));
    Ok(())
}

/// Run stages 1-4: walk, classify, merge, adopt, validate, settle each outcome. Writes nothing.
///
/// # Errors
///
/// A message for a missing layer or a read failure.
pub fn plan(stage: &Stage<'_>, plugin: &Path) -> Result<Plan, String> {
    let base_root = stage
        .project
        .join(jack_config::PROJECT_SETTINGS_DIR)
        .join(BASE_DIR);
    let configured = adopt::configured_servers(stage.jack_home, stage.project);
    let facts = fs::read(
        stage
            .project
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join(adopt::PROJECT_FACTS_FILE),
    )
    .ok()
    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    .filter(|text| !text.trim().is_empty());

    let layers = source_layers(stage.project);
    if layers.is_empty() {
        return Err(format!(
            "{} holds no source layer ({}) — nothing to merge",
            stage.project.display(),
            ident::SOURCE_CONFIG_DIR_NAMES.join(", ")
        ));
    }

    let mut out = Plan {
        items: Vec::new(),
        notes: vec![if base_root.is_dir() {
            format!("base: {}", base_root.display())
        } else {
            format!(
                "base: none yet ({}) — with nothing to compare, every source item counts as new and \
                 the base is stored after this run",
                base_root.display()
            )
        }],
        plugin: plugin.to_path_buf(),
    };
    if let Some(id) = stage.evidence {
        out.notes
            .push(format!("evidence: the source session {id}'s own edits"));
    }

    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    for found in walk(&layers) {
        // A rel in two layers: the FIRST layer wins, matching the loader's order; the walk's second
        // occurrence is reported rather than silently merged into the first.
        if !seen.insert(found.rel.clone()) {
            out.notes.push(format!(
                "{}: {} is also in another layer; the first layer wins",
                found.name,
                found.rel.display()
            ));
            continue;
        }

        let ours_path = plugin.join(&found.rel);
        let theirs_raw =
            fs::read(&found.path).map_err(|e| format!("read {}: {e}", found.path.display()))?;
        // §6 first: the merge edits what the COPY would have landed, so a path baked into the source
        // file is rewritten before it is compared with Jack's already-rewritten copy. The rewrite is
        // idempotent and a no-op on `ours`, which no longer names the source root.
        let theirs = String::from_utf8_lossy(&config_import::rewrite_paths(
            &theirs_raw,
            &found.root,
            plugin,
        ))
        .into_owned();
        let ours = fs::read(&ours_path)
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let base = fs::read(base_path(&base_root, &found.rel))
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned());

        // Adopt the SOURCE side before any comparison. Adoption is the transform that turns a source
        // item into a Jack item, so base, `ours` and `theirs` must all be in that form or the base
        // never matches what it is compared with: the stored base would keep re-injecting the runtime
        // block as a "source change" on every run and a converged tree would never read as current.
        // Adoption is idempotent, so the second pass over the merged text below is a no-op for the
        // parts this one already did.
        let category = if found.category == "agent" {
            adopt::AGENTS_DIR
        } else {
            adopt::SKILLS_DIR
        };
        let (theirs_adopted, dropped) =
            adopt::adopt_text(&theirs, category, &configured, facts.as_deref());
        for (server, count) in &dropped {
            out.notes.push(format!(
                "{}: {count} tool(s) from unconfigured server {server} removed",
                found.name
            ));
        }

        let finding = classify(base.as_deref(), ours.as_deref(), &theirs_adopted);
        if finding == Finding::Current {
            let mut settled = quiet(&found, Outcome::Skipped);
            // Content agrees, but a tree with no base yet still has to STORE one — otherwise this
            // item stays "no base, treat as new" for ever and never stops being re-examined.
            if base.is_none() {
                settled.base_text = reconcile(None, &theirs_adopted, &theirs_adopted, &[]);
            }
            out.items.push(settled);
            continue;
        }

        let merged = merge_units(base.as_deref(), ours.as_deref(), &theirs_adopted);
        let mut text = merged.text.clone();
        let mut resolutions = Vec::new();
        let mut unresolved = Vec::new();
        if !merged.conflicts.is_empty() {
            match stage.resolver.resolve(&ConflictRequest {
                name: found.name.clone(),
                evidence: stage.evidence.map(str::to_string),
                conflicts: merged.conflicts.clone(),
            }) {
                Ok(answers) => {
                    let (resolved_text, applied) =
                        apply_resolutions(&merged.text, &answers, &mut unresolved);
                    text = resolved_text;
                    resolutions = applied;
                }
                Err(why) => {
                    unresolved.extend(merged.conflicts.iter().map(|c| c.unit.clone()));
                    out.notes.push(format!("{}: {why}", found.name));
                }
            }
        }

        // Stage 3: adopt the MERGED text, then validate it. Adoption is what makes the result a Jack
        // item rather than a source item sitting in Jack's tree, and it is the same transform the
        // first import applies.
        let (adopted, dropped_later) =
            adopt::adopt_text(&text, category, &configured, facts.as_deref());
        let adoption = Adoption {
            diff: diff(&text, &adopted),
            invalid: validate(&adopted, &found.root, &configured),
        };
        for (server, count) in dropped_later {
            out.notes.push(format!(
                "{}: {count} tool(s) from unconfigured server {server} removed (merge pass)",
                found.name
            ));
        }

        // Converged: the merge produced exactly what is already on disk. The CONTENT is not the
        // whole story though — the base is Jack's memory of what the source last said, and a
        // first-ever run starts with none. So a converged item still settles its base and only
        // skips the write when that base already matches; otherwise the next run would re-detect
        // the same sections as source edits forever.
        if ours.as_deref() == Some(adopted.as_str()) {
            // No `still_open`: a removal must LEAVE the base or it re-reports for ever, and this is
            // exactly the run that first sees it.
            let settled_base = reconcile(base.as_deref(), &theirs_adopted, &adopted, &[]);
            if base.as_deref() == Some(settled_base.as_str()) {
                out.items.push(quiet(&found, Outcome::Skipped));
                continue;
            }
            let mut settled = quiet(&found, Outcome::Skipped);
            settled.base_text = settled_base;
            // The content converged, but the removal it reports is still news, and dropping it from
            // the base is what stops it re-reporting next run. Carry it so first sight is printed.
            settled.removals = merged.removals.clone();
            out.items.push(settled);
            continue;
        }

        // Settle the outcome: refusal first, then invalidity, then the unresolved hunks, then the
        // work. A held item keeps its diffs so the review can show WHY it is held.
        let (outcome, held) = if !stage.accept.allows(&found.name) {
            (Outcome::Kept, Some("refused (not in --accept)".to_string()))
        } else if !adoption.valid() {
            (
                Outcome::Kept,
                Some("adoption validation failed — see below".to_string()),
            )
        } else if !unresolved.is_empty() {
            (
                Outcome::Kept,
                Some(format!(
                    "{} section(s) still conflicting; Jack's text kept",
                    unresolved.len()
                )),
            )
        } else if finding == Finding::JackChanged {
            (Outcome::Skipped, None)
        } else if !merged.conflicts.is_empty() {
            (Outcome::ConflictResolved, None)
        } else if finding == Finding::SourceNew || ours.is_none() {
            (Outcome::New, None)
        } else if finding == Finding::BothChanged || base.is_none() {
            // Both sides moved, but only in sections the other side left alone: a merge, and worth
            // the distinct word so a reviewer can tell it from a one-sided update.
            (Outcome::Merged, None)
        } else {
            (Outcome::Updated, None)
        };

        // Sections still open at the end: only a genuine unresolved conflict. A REMOVAL is settled
        // once reported — `reconcile` drops it from the base — so the next run does not re-report it;
        // the section itself stays in Jack's file regardless.
        let still_open: Vec<String> = unresolved.clone();
        // Read before the struct literal moves `held` in: field initialisers run in written order.
        let is_held = held.is_some();

        out.items.push(ItemPlan {
            category: found.category,
            name: found.name,
            rel: found.rel,
            finding,
            outcome,
            held,
            merged: outcome.writes().then_some(adopted.clone()),
            // A HELD item (refused, invalid, or still unresolved) does not advance the base: the
            // source's pending edit has not landed, and settling the base would make the next run
            // read it as already imported and quietly drop it.
            base_text: if is_held {
                String::new()
            } else {
                reconcile(base.as_deref(), &theirs_adopted, &adopted, &still_open)
            },
            merge_diff: diff(ours.as_deref().unwrap_or_default(), &text),
            adoption,
            resolutions,
            removals: merged.removals,
            unresolved,
        });
    }
    Ok(out)
}

/// Stage 1's decision for one item, from the base, Jack's copy and the source's.
///
/// Presence decides first, because a base and a file disagreeing about existence is not a content
/// question at all; only then do the two independent "did it move" answers decide the rest. This is
/// the classification the whole pipeline hangs on, so it is its own function and its own tests.
fn classify(base: Option<&str>, ours: Option<&str>, theirs: &str) -> Finding {
    match (base, ours) {
        // No base: either a genuinely new item, or a tree imported before bases were kept. Both are
        // "treat as new" — with nothing to compare the additive read is to keep what Jack has and add
        // what it has not.
        (None, None) => Finding::SourceNew,
        (None, Some(ours)) if ours == theirs => Finding::Current,
        (None, Some(_)) => Finding::SourceNew,
        // Jack deleted an adopted item. Additive, so it is reported rather than restored.
        (Some(_), None) => Finding::DeletedInJack,
        (Some(base), Some(ours)) => {
            let source_moved = base != theirs;
            let jack_moved = base != ours;
            match (source_moved, jack_moved) {
                (false, false) => Finding::Current,
                (true, false) => Finding::SourceChanged,
                (false, true) => Finding::JackChanged,
                (true, true) => Finding::BothChanged,
            }
        }
    }
}

/// An item with nothing to report but its row.
fn quiet(found: &Found, outcome: Outcome) -> ItemPlan {
    ItemPlan {
        category: found.category,
        name: found.name.clone(),
        rel: found.rel.clone(),
        finding: Finding::Current,
        outcome,
        held: None,
        merged: None,
        base_text: String::new(),
        merge_diff: String::new(),
        adoption: Adoption::default(),
        resolutions: Vec::new(),
        removals: Vec::new(),
        unresolved: Vec::new(),
    }
}

/// Write an accepted item, and its base copy (stage 5, one item).
///
/// The base is [`ItemPlan::base_text`], not the merged text: the merged text carries every Jack-only
/// block, so storing it would make the next run read each one as already current and the source's next
/// edit to that section would vanish into it. See [`reconcile`] for what the base does hold.
///
/// # Errors
///
/// A message when either write fails.
pub fn apply_item(plugin: &Path, base_root: &Path, item: &ItemPlan) -> Result<(), String> {
    // An item may carry a base without carrying a write: a converged item settles its base and
    // leaves the file alone, so the next run compares against the source instead of re-reporting it.
    if let Some(text) = item.merged.as_deref() {
        let dest = plugin.join(&item.rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::write(&dest, text).map_err(|e| format!("write {}: {e}", dest.display()))?;
    }
    if item.base_text.is_empty() {
        return Ok(());
    }
    let base = base_path(base_root, &item.rel);
    if let Some(parent) = base.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::write(&base, &item.base_text).map_err(|e| format!("write {}: {e}", base.display()))?;
    Ok(())
}

/// The source session's own recent turns, as the resolver's evidence (ruling 2).
///
/// Bounded to the transcript's tail: the intent behind a delta is in the latest few turns, and a whole
/// transcript would bury it. `None` when the id is unknown — a missing session narrows the resolver's
/// context, which is a note rather than a failure.
#[must_use]
pub fn evidence(root: &Path, id: &str) -> Option<String> {
    let entries = session::scan(root);
    let entry = if id == "latest" {
        session::latest(&entries)?.clone()
    } else {
        entries.into_iter().find(|e| e.id == id)?
    };
    let bytes = fs::read(&entry.path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut tail: Vec<&str> = text.lines().rev().take(80).collect();
    tail.reverse();
    Some(tail.join("\n"))
}

/// The live resolver (#793 stage 2): one model call per item carrying conflicts.
///
/// Deliberately not a sub-agent. A conflict hunk is a placement question over text the pipeline
/// already isolated, so it needs no tools, no turn loop and no transcript — the agent loop would
/// spend a session's worth of machinery to ask one question and would write tool rows the merge does
/// not use. It also keeps the answer checkable: the model is handed ONLY the three texts and the
/// evidence, and returns `@@ unit` + body blocks, which is the same shape a stub in a test returns.
///
/// Gated with the transport: a default-feature build has no provider, and the pipeline is complete
/// without one (every conflict simply stays unapplied, which is the additive failure).
#[cfg(feature = "live-transport")]
pub struct LiveResolver {
    provider: std::sync::Arc<dyn jack_provider::Provider>,
    model: String,
}

#[cfg(feature = "live-transport")]
impl LiveResolver {
    /// Build the resolver from the run's environment, or say why it cannot be armed.
    ///
    /// # Errors
    ///
    /// The reason when no endpoint or model is configured, or the adapter does not build.
    pub fn from_env() -> Result<Self, String> {
        let model = jack_config::env_first_set(jack_config::MODEL_KEYS)
            .filter(|m| !m.trim().is_empty())
            .ok_or_else(|| {
                format!(
                    "no model configured ({})",
                    jack_config::MODEL_KEYS.join(", ")
                )
            })?;
        let provider = crate::turn::live_provider(
            &jack_config::env_first_set(jack_config::PROVIDER_KEYS)
                .unwrap_or_else(|| jack_provider::ADAPTER_ANTHROPIC.to_string()),
        )
        .map_err(|e| format!("provider: {e}"))?;
        Ok(Self { provider, model })
    }

    /// The request for one item.
    fn request(&self, ask: &ConflictRequest) -> jack_provider::Request {
        let mut user = String::from(
            "You are merging two versions of ONE markdown file (an agent or skill of a coding CLI \
             being ported to Jack).\n\
             BASE is the pristine copy. THEIRS is the newer source edit. OURS is Jack's adopted copy, \
             which carries blocks only Jack has (a runtime preamble, branch rules, local fixes).\n\n\
             Rule: the merge is ADDITIVE. Preserve every Jack-only block. Port what THEIRS changed. \
             Never delete a section THEIRS still has.\n\n\
             For each conflicted section answer with:\n\
             @@ <the exact ## heading, or @@ (empty) for the frontmatter>\n\
             <the merged body, whole>\n\
             -- why: <one line>\n\
             Use only sections named below, and change nothing else.\n",
        );
        if let Some(evidence) = &ask.evidence {
            user.push_str("\nThe operator's own edits in the source session, for intent:\n");
            user.push_str(evidence);
            user.push('\n');
        }
        for conflict in &ask.conflicts {
            let unit = if conflict.unit.is_empty() {
                "(frontmatter)"
            } else {
                conflict.unit.as_str()
            };
            user.push_str(&format!(
                "\n=== SECTION {unit} ===\n--- BASE ---\n{}\n--- OURS (Jack) ---\n{}\n--- THEIRS (source) ---\n{}\n",
                conflict.base, conflict.ours, conflict.theirs
            ));
        }
        jack_provider::Request {
            model: self.model.clone(),
            system: Some(
                "You merge files precisely. You answer only in the requested `@@` block form, \
                 never in prose, and you never drop a section you were not asked about."
                    .to_string(),
            ),
            messages: vec![jack_provider::Message {
                role: jack_provider::Role::User,
                content: vec![jack_provider::ContentBlock::Text { text: user }],
                is_meta: false,
                origin: jack_provider::Origin::Operator,
            }],
            tools: Vec::new(),
            max_tokens: 8000,
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            output_format: None,
        }
    }
}

#[cfg(feature = "live-transport")]
impl Resolver for LiveResolver {
    fn resolve(&self, ask: &ConflictRequest) -> Result<Vec<Resolution>, String> {
        // `takeover merge` is dispatched from inside the CLI's own multi-thread runtime, and the
        // provider's `block_on` would panic there ("Cannot start a runtime from within a runtime").
        // So the call is handed to a plain OS thread — the same seam `deferred.rs` uses for its tool
        // gate — and the answer comes back over the join handle.
        let provider = std::sync::Arc::clone(&self.provider);
        let request = self.request(ask);
        let answer = std::thread::Builder::new()
            .name("jack-takeover-merge".to_string())
            .spawn(move || collect(provider.as_ref(), request))
            .map_err(|e| format!("spawn: {e}"))?
            .join()
            .map_err(|_| "resolver thread panicked".to_string())??;
        let blocks = parse_blocks(&answer);
        if blocks.is_empty() {
            return Err(format!("no parsable `@@` block in the answer: {answer}"));
        }
        Ok(blocks)
    }
}

/// Drive one request to completion, off the CLI's runtime, and return the text it produced.
#[cfg(feature = "live-transport")]
fn collect(
    provider: &dyn jack_provider::Provider,
    request: jack_provider::Request,
) -> Result<String, String> {
    use futures_util::StreamExt;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime: {e}"))?;
    // `stream()` is called INSIDE the runtime: a reqwest transport needs a reactor to start a
    // request, and calling it from the bare thread is "there is no reactor running".
    runtime.block_on(async {
        let mut stream = provider
            .stream(request)
            .map_err(|e| format!("start: {e}"))?;
        let mut out = String::new();
        // A `Result` frame is a hard stop: a half-parsed answer would resolve sections from a
        // truncated document, which is worse than reporting the conflict unapplied.
        while let Some(frame) = stream.next().await {
            if let jack_provider::Event::TextDelta { text } =
                frame.map_err(|e| format!("stream: {e}"))?
            {
                out.push_str(&text);
            }
        }
        Ok(out)
    })
}

/// Parse a resolver's answer into resolutions.
///
/// `@@ <unit>` opens a section and every following line up to the next `@@` is its body; a trailing
/// `-- why: …` line is taken out of the body into the reason. Forgiving on purpose: a model that
/// adds a fence or a stray blank line around a block still lands.
#[must_use]
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
pub fn parse_blocks(answer: &str) -> Vec<Resolution> {
    let mut out: Vec<Resolution> = Vec::new();
    for line in answer.lines() {
        if let Some(unit) = line.trim_start().strip_prefix("@@") {
            out.push(Resolution {
                unit: unit.trim().to_string(),
                text: String::new(),
                why: "resolved".to_string(),
            });
            continue;
        }
        let Some(current) = out.last_mut() else {
            continue;
        };
        if line.starts_with("```") {
            continue;
        }
        match line.trim_start().strip_prefix("-- why:") {
            Some(why) if current.text.trim_end().ends_with('\n') || !current.text.is_empty() => {
                current.why = why.trim().to_string();
            }
            Some(why) => current.why = why.trim().to_string(),
            None => {
                current.text.push_str(line);
                current.text.push('\n');
            }
        }
    }
    for resolution in &mut out {
        // Keep the section's own trailing blank line count stable: the merged document is a
        // concatenation of bodies, so a missing newline would glue two sections together.
        if !resolution.text.is_empty() && !resolution.text.ends_with('\n') {
            resolution.text.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{armed_from, classify, merge_units, parse_blocks, reconcile, Finding};

    const BASE: &str = "---\nname: a\n---\n\n## Keep\nshared\n\n## Loose\nold\n";

    /// #793/#824: the gate is a pure function of the env value, default ON — an absent, empty or
    /// unrecognised value arms the write, and only an explicit falsy one opts out.
    #[test]
    fn the_agentic_gate_defaults_on_and_reads_the_falsy_spellings() {
        assert!(armed_from(|_| None), "an absent knob must arm the write");
        for on in ["", "  ", "1", "true", "yes", "on", "unrecognised"] {
            assert!(
                armed_from(|_| Some(on.to_string())),
                "{on:?} must arm the write"
            );
        }
        for off in ["0", "false", "FALSE", "no", "off", " OFF "] {
            assert!(
                !armed_from(|_| Some(off.to_string())),
                "{off:?} must opt the write out"
            );
        }
    }

    #[test]
    fn presence_decides_before_content() {
        // A base but no Jack file is a deletion, not a source change — restoring it would undo a
        // deliberate removal; reporting it is the additive read.
        assert_eq!(classify(Some(BASE), None, BASE), Finding::DeletedInJack);
        // Nothing anywhere: the item is new, whatever the source says.
        assert_eq!(classify(None, None, "x"), Finding::SourceNew);
        // Equal content on both sides is current, even with no base.
        assert_eq!(classify(None, Some(BASE), BASE), Finding::Current);
    }

    #[test]
    fn only_the_moved_side_is_named() {
        let theirs = BASE.replace("old", "new");
        let ours = BASE.replace("shared", "mine");
        assert_eq!(
            classify(Some(BASE), Some(BASE), &theirs),
            Finding::SourceChanged
        );
        assert_eq!(
            classify(Some(BASE), Some(ours.as_str()), BASE),
            Finding::JackChanged
        );
        assert_eq!(
            classify(Some(BASE), Some(ours.as_str()), &theirs),
            Finding::BothChanged
        );
        assert_eq!(classify(Some(BASE), Some(BASE), BASE), Finding::Current);
    }

    #[test]
    fn a_jack_only_section_is_never_removed() {
        let ours = format!("{BASE}\n## Jack only\nlocal\n");
        let merged = merge_units(Some(BASE), Some(ours.as_str()), BASE);
        assert!(
            merged.text.contains("## Jack only"),
            "kept:\n{}",
            merged.text
        );
        assert!(merged.removals.is_empty(), "and not reported as a removal");
    }

    #[test]
    fn a_source_removal_is_reported_and_the_section_kept() {
        let theirs = BASE.replace("\n## Loose\nold\n", "");
        let merged = merge_units(Some(BASE), Some(BASE), &theirs);
        assert!(merged.text.contains("## Loose"), "kept:\n{}", merged.text);
        assert_eq!(merged.removals, vec!["## Loose".to_string()], "reported");
    }

    #[test]
    fn a_source_change_ports_into_jacks_document() {
        let theirs = BASE.replace("old", "new");
        let ours = format!("{BASE}\n## Jack only\nlocal\n");
        let merged = merge_units(Some(BASE), Some(ours.as_str()), &theirs);
        assert!(merged.text.contains("new"), "ported:\n{}", merged.text);
        assert!(
            merged.text.contains("## Jack only"),
            "additive:\n{}",
            merged.text
        );
        assert!(
            merged.conflicts.is_empty(),
            "a one-sided edit is not a conflict"
        );
    }

    #[test]
    fn an_ancestor_the_source_left_alone_stays_jacks() {
        let ours = BASE.replace("shared", "mine");
        let merged = merge_units(Some(BASE), Some(ours.as_str()), BASE);
        assert!(
            merged.text.contains("mine"),
            "Jack's text kept:\n{}",
            merged.text
        );
    }

    #[test]
    fn a_repeated_heading_loses_nothing() {
        let doc = "---\nname: a\n---\n\n## Keep\none\n\n## Keep\ntwo\n";
        let merged = merge_units(Some(doc), Some(doc), doc);
        // A repeated heading is the document itself, so untouched text keeps both bodies.
        assert!(
            merged.text.contains("one") && merged.text.contains("two"),
            "{}",
            merged.text
        );
        assert!(merged.conflicts.is_empty() && merged.removals.is_empty());
    }

    /// The base converges: taking what `merge_units` produced and settling it must make the NEXT
    /// classify say `Current`, or a run re-reports itself for ever.
    #[test]
    fn settling_the_base_makes_the_next_run_current() {
        let theirs = BASE.replace("old", "new");
        let merged = merge_units(Some(BASE), Some(BASE), &theirs);
        let adopted = merged.text.clone();
        let base = reconcile(Some(BASE), &theirs, &adopted, &[]);
        assert_eq!(
            classify(Some(base.as_str()), Some(adopted.as_str()), &theirs),
            Finding::Current
        );
    }

    #[test]
    fn a_removal_leaves_the_base_so_it_reports_once() {
        let theirs = BASE.replace("\n## Loose\nold\n", "");
        let merged = merge_units(Some(BASE), Some(BASE), &theirs);
        let base = reconcile(Some(BASE), &theirs, &merged.text, &[]);
        assert!(!base.contains("## Loose"), "dropped from the base:\n{base}");
        assert!(merged.text.contains("## Loose"), "but kept in the item");
        // Second run: the source is unchanged, so nothing is left to report.
        let again = merge_units(Some(base.as_str()), Some(merged.text.as_str()), &theirs);
        assert!(
            again.removals.is_empty(),
            "reported once: {:?}",
            again.removals
        );
    }

    #[test]
    fn a_jack_only_section_stays_out_of_the_base() {
        let ours = format!("{BASE}\n## Jack only\nlocal\n");
        let merged = merge_units(Some(BASE), Some(ours.as_str()), BASE);
        let base = reconcile(Some(BASE), BASE, &merged.text, &[]);
        assert!(!base.contains("## Jack only"), "not the source's:\n{base}");
    }

    #[test]
    fn an_open_conflict_keeps_the_old_base_text() {
        let theirs = BASE.replace("old", "new");
        let ours = BASE.replace("old", "mine");
        let merged = merge_units(Some(BASE), Some(ours.as_str()), &theirs);
        assert_eq!(
            merged.conflicts.len(),
            1,
            "the section both rewrote: {:?}",
            merged.conflicts
        );
        // Jack's answer was applied into the document; the base must NOT adopt it.
        let open = vec!["## Loose".to_string()];
        let base = reconcile(Some(BASE), &theirs, &merged.text, &open);
        assert!(base.contains("old"), "the ancestor stays:\n{base}");
        let again = merge_units(Some(base.as_str()), Some(merged.text.as_str()), &theirs);
        assert_eq!(
            again.conflicts.len(),
            1,
            "still a conflict next run: {:?}",
            again.conflicts
        );
    }

    #[test]
    fn the_frontmatter_always_survives_the_settle() {
        let theirs = BASE.replace("\n## Loose\nold\n", "");
        let merged = merge_units(Some(BASE), Some(BASE), &theirs);
        let base = reconcile(Some(BASE), &theirs, &merged.text, &[]);
        assert!(base.contains("name: a"), "frontmatter kept:\n{base}");
    }

    #[test]
    fn a_resolver_answer_parses_into_a_resolution() {
        let blocks = parse_blocks("@@ ## Loose\nnew body\n-- why: the source is newer\n");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].unit, "## Loose");
        assert!(blocks[0].text.contains("new body"));
        assert_eq!(blocks[0].why, "the source is newer");
    }

    #[test]
    fn prose_before_the_first_block_is_ignored() {
        let blocks = parse_blocks("Here is the merge:\n\n@@ ## Loose\nbody\n");
        assert_eq!(blocks.len(), 1, "only the block: {blocks:?}");
        assert_eq!(blocks[0].unit, "## Loose");
    }
}
