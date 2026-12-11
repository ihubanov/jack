//! The import report: what each item would do, or did (spec §3.4, §3.5, §5.1).
//!
//! One report type serves `--dry-run` and a real run, so the dry run's answer and the real run's
//! actions are computed by the same code — a dry run that predicts something else is a bug, not a
//! summary.
//!
//! ## The columns are what the operator acts on (#743)
//!
//! A row used to be `category action path`, and for a skill the path ended in `SKILL.md` — so a
//! tree of eighteen skills printed eighteen identical rows and a reader could not tell which skill
//! landed where. Every row now carries the item's **name** (a skill's directory, an agent's file
//! stem) and the **layer** it lands in (`user` / `project`), because those are the two facts the
//! operator was missing: *which* item, and *where*.
//!
//! ## Skips are grouped, not enumerated (#743)
//!
//! A source tree carries backups, disabled copies and stray dotfiles; §5.1 skips each of them with a
//! named reason, and a row each turned a one-line finding into a wall. Skips are therefore collated
//! per category and reason into one row, which still NAMES the reason and points at the items —
//! grouped without being hidden.

use std::path::PathBuf;

/// What happened, or would happen, to one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The destination did not exist and was (or would be) created.
    Create,
    /// The destination existed and `--force` replaced it.
    Overwrite,
    /// Nothing to do; the reason says why.
    Skip(SkipReason),
    /// The destination existed and `--force` was not given. Never written, and the run CONTINUES.
    ///
    /// Reported as `exists, kept`. Before #743 the first one aborted the import, so a second run
    /// over an already-imported tree wrote nothing and reported a wall of
    /// `refusing to overwrite …` lines joined onto one line.
    Refused,
}

/// Why an item was skipped. Named, never a bare bool (spec §5.1: "skipped with a named reason").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// A `.off` / `.bak*` sidecar: the live name is what imports (§5.1).
    NotTheLiveName,
    /// The source item's shape is not what the destination expects.
    StructuralMismatch,
    /// The destination already holds exactly this content.
    AlreadyCurrent,
    /// A library being adopted as a skill whose name is already taken (#759 repair 3).
    ///
    /// A clash is not an error and not a silent overwrite: the existing skill keeps the name and the
    /// report says so, because two skills answering to one name is a defect either way.
    NameClash,
    /// The destination is already served LIVE from the source install (#882), so a copy here would
    /// freeze it and then shadow the live one — the defect this fixes. Not a failure: nothing lands
    /// because nothing needs to.
    ReadLive,
}

/// Every [`SkipReason`], in report order — the order the grouped rows print in.
const SKIP_REASONS: [SkipReason; 5] = [
    SkipReason::NotTheLiveName,
    SkipReason::StructuralMismatch,
    SkipReason::AlreadyCurrent,
    SkipReason::NameClash,
    SkipReason::ReadLive,
];

impl SkipReason {
    /// The word the report prints.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::NotTheLiveName => "not the live name",
            Self::StructuralMismatch => "structural mismatch",
            Self::AlreadyCurrent => "already current",
            Self::NameClash => "name already taken",
            Self::ReadLive => "read live",
        }
    }

    /// What a grouped row calls the items it holds — the noun the operator reads after the count.
    ///
    /// The operator's own wording was `skipped: N backups` (#743), so that is what the first row
    /// says. A sidecar is a backup OF the live file, which is why the word fits even though the
    /// rule that skips it is about the name.
    #[must_use]
    fn noun(self) -> &'static str {
        match self {
            Self::NotTheLiveName => "backup(s)",
            Self::StructuralMismatch => "item(s)",
            Self::AlreadyCurrent => "item(s)",
            Self::NameClash => "library(ies)",
            Self::ReadLive => "item(s)",
        }
    }
}

impl Action {
    /// The word the report prints, in the tense the run actually happened in (#736).
    ///
    /// `dry_run` selects the tense: a `--dry-run` row says what it **would** do (`would create`)
    /// and a real run says what it **did** (`created`). One word for both surfaces was the
    /// operator's complaint — a dry run printing `create` was indistinguishable from an import
    /// that had already happened, so the only thing separating "nothing was written" from "it
    /// wrote" was a trailing diagnostic on the *other* stream, which a caller reading the rows
    /// never sees.
    ///
    /// `skip` carries no tense: it is not a write in any mode. `refused` reads `exists, kept`
    /// (#743) — the wording states the OUTCOME (the destination on disk was left alone) rather than
    /// the mechanism, because "refused" alone did not say whether anything had been overwritten.
    #[must_use]
    pub fn label(self, dry_run: bool) -> &'static str {
        match (self, dry_run) {
            (Self::Create, true) => "would create",
            (Self::Create, false) => "created",
            (Self::Overwrite, true) => "would overwrite",
            (Self::Overwrite, false) => "overwritten",
            (Self::Skip(_), _) => "skip",
            (Self::Refused, _) => "exists, kept",
        }
    }
}

/// The layer an item lands in (§5.1: the config home is `user`, `<cwd>/.jack` is `project`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// Jack's config home — `<config-home>/…`.
    User,
    /// The repository's own layer — `<cwd>/.jack/…`.
    Project,
}

impl Layer {
    /// The word the report prints.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

/// One item's outcome.
#[derive(Debug, Clone)]
pub struct ItemReport {
    /// Which category it belongs to: `agent`, `skill`, `command`, `hook`, `session`.
    pub category: &'static str,
    /// The source path it came from.
    pub source: PathBuf,
    /// Where it lands, or would land.
    pub destination: PathBuf,
    /// What happened.
    pub action: Action,
    /// The layer it lands in; `None` when the action is a skip (nothing was planned to land).
    pub layer: Option<Layer>,
    /// The name the operator recognises it by: a skill's DIRECTORY (#743 — printing `SKILL.md`
    /// named the file every skill shares instead of the skill), an agent's file stem, a command's
    /// stem, a hook's file name. For a file nested inside a skill it is `<skill>/<subdir>/<file>`,
    /// so two `references/notes.md` from different skills stay distinct.
    pub name: String,
}

/// The width of the action column.
///
/// Wide enough for the longest word either tense prints — `would overwrite` and `exists, kept` — so
/// the path stays in one column in a dry run and a real run of the SAME item, which is what makes
/// the two reports comparable line for line.
const ACTION_COL: usize = 17;

/// The width of the layer column — `project` is the longest label.
const LAYER_COL: usize = 8;

/// The width of the name column. A longer name is elided at a word boundary by
/// [`crate::takeover::session::elide`], so the path after it keeps its column.
const NAME_COL: usize = 26;

/// How many items a grouped skip row names before it summarises the rest.
///
/// The count is always exact; the names are a pointer so the operator can find the files. Beyond
/// this the row would be a wall again, which is what grouping exists to stop.
const SKIP_EXAMPLES: usize = 3;

impl ItemReport {
    /// Render one row: `category  action  layer  name  path`.
    ///
    /// A `skip` has no destination — nothing was planned to land — so its row names the SOURCE
    /// path. Printing the empty destination it never had would tell a caller nothing about which
    /// file was passed over.
    ///
    /// `dry_run` reaches the row because the verb is tense-dependent (#736): the same item is
    /// `would create <path>` on a dry run and `created <path>` on the run that did it. The path is
    /// printed in BOTH — it is the thing the operator acts on, and a dry run that named the
    /// destination only in the real run's report would leave them guessing where the import lands.
    #[must_use]
    pub fn row(&self, dry_run: bool) -> String {
        let path = match self.action {
            Action::Skip(_) => &self.source,
            _ => &self.destination,
        };
        let label = self.action.label(dry_run);
        let layer = self.layer.map_or("-", Layer::label);
        let name = crate::takeover::session::elide(&self.name, NAME_COL);
        match self.action {
            Action::Skip(reason) => format!(
                "{:<8} {:<width$} {layer:<lw$} {name:<nw$} {} ({})",
                self.category,
                label,
                path.display(),
                reason.label(),
                width = ACTION_COL,
                lw = LAYER_COL,
                nw = NAME_COL
            ),
            _ => format!(
                "{:<8} {:<width$} {layer:<lw$} {name:<nw$} {}",
                self.category,
                label,
                path.display(),
                width = ACTION_COL,
                lw = LAYER_COL,
                nw = NAME_COL
            ),
        }
    }
}

/// The whole run.
#[derive(Debug, Default)]
pub struct Report {
    /// Every item, in the order the walk produced it.
    pub items: Vec<ItemReport>,
    /// Lines printed after the rows: the destination roots the run chose, and what each copied hook
    /// still needs before it can run (#743).
    ///
    /// A note is prose the operator reads rather than a row, because it describes the import as a
    /// whole — a destination root, or a settings entry the run did NOT write — and not one item's
    /// outcome.
    pub notes: Vec<String>,
}

/// The banner a `--dry-run` report leads with (#736).
///
/// A phase marker, not a per-item word: the tense on each row (`would create`) says what one line
/// would do, and this says so for the WHOLE block, before a reader has had to infer it from the
/// columns. The operator's complaint was that a dry run and a real run rendered identically; a
/// report that has to be classified by comparing verbs is still doing that, so the mode is
/// announced once at the top where a person (and a script) meets it first.
pub const DRY_RUN_HEADER: &str = "DRY RUN — nothing will be written";

impl Report {
    /// The header line a run leads with, or `None` for a real run (#736).
    ///
    /// Only a dry run is announced. A real import needs no banner: `created <path>` is the claim,
    /// and a "REAL RUN" header would be noise over a report that already says what it did.
    #[must_use]
    pub fn header(dry_run: bool) -> Option<&'static str> {
        dry_run.then_some(DRY_RUN_HEADER)
    }

    /// The whole report as lines, in reading order: the header, the item rows, the grouped skips,
    /// then the notes.
    ///
    /// One renderer for both surfaces, so `jack takeover config` and `/takeover config` cannot
    /// drift apart — and so the grouping rules live in one place instead of being re-applied by
    /// every caller.
    #[must_use]
    pub fn lines(&self, dry_run: bool) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(header) = Self::header(dry_run) {
            out.push(header.to_string());
        }
        for item in self
            .items
            .iter()
            .filter(|i| !matches!(i.action, Action::Skip(_)))
        {
            out.push(item.row(dry_run));
        }
        out.extend(self.skip_rows());
        out.extend(self.notes.iter().cloned());
        out
    }

    /// One row per (category, reason) for the items that were passed over (#743).
    ///
    /// Ordered by category, then by [`SKIP_REASONS`], so two runs over one tree print the same rows
    /// in the same order. The count is exact and the examples are named, so grouping never turns a
    /// reachable finding into a bare number: `skipped: 12 backups` alone would be a dead end, and
    /// this is `skipped: 12 backup(s) (not the live name): a.bak, b.bak, c.bak, … 9 more`.
    fn skip_rows(&self) -> Vec<String> {
        let mut out = Vec::new();
        for category in ["agent", "skill", "command", "hook", "session"] {
            for reason in SKIP_REASONS {
                let items: Vec<&ItemReport> = self
                    .items
                    .iter()
                    .filter(|i| i.category == category && i.action == Action::Skip(reason))
                    .collect();
                if items.is_empty() {
                    continue;
                }
                let mut text = format!(
                    "skipped: {} {} ({})",
                    items.len(),
                    reason.noun(),
                    reason.label()
                );
                let names: Vec<&str> = items
                    .iter()
                    .take(SKIP_EXAMPLES)
                    .map(|i| i.name.as_str())
                    .collect();
                text.push_str(": ");
                text.push_str(&names.join(", "));
                if items.len() > names.len() {
                    text.push_str(&format!(", … {} more", items.len() - names.len()));
                }
                out.push(format!(
                    "{:<8} {:<width$} {}",
                    category,
                    "skip",
                    text,
                    width = ACTION_COL
                ));
            }
        }
        out
    }

    /// Whether any item would write, or did.
    #[must_use]
    pub fn any_write(&self) -> bool {
        self.items
            .iter()
            .any(|i| matches!(i.action, Action::Create | Action::Overwrite))
    }

    /// Whether a write was declined for want of `--force`.
    #[cfg(test)]
    #[must_use]
    pub fn any_refused(&self) -> bool {
        self.items.iter().any(|i| i.action == Action::Refused)
    }

    /// The paths of every kept destination, for the stderr summary (§3.5).
    #[must_use]
    pub fn refused_paths(&self) -> Vec<&PathBuf> {
        self.items
            .iter()
            .filter(|i| i.action == Action::Refused)
            .map(|i| &i.destination)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(
        category: &'static str,
        name: &str,
        action: Action,
        layer: Option<Layer>,
    ) -> ItemReport {
        ItemReport {
            category,
            source: PathBuf::from(format!("/src/{category}s/{name}")),
            destination: PathBuf::from(format!("/home/u/.jack/{category}s/{name}")),
            action,
            layer,
            name: name.to_string(),
        }
    }

    #[test]
    fn a_skipped_row_names_its_reason() {
        let row = item(
            "skill",
            "burp-api/SKILL.md.off",
            Action::Skip(SkipReason::NotTheLiveName),
            None,
        )
        .row(false);
        assert!(row.starts_with("skill    skip"), "got {row}");
        assert!(row.ends_with("(not the live name)"), "got {row}");
    }

    /// #736: the same item reads `would create <path>` on a dry run and `created <path>` on the
    /// run that did it — and the PATH is in both, so a dry run tells the operator where it lands.
    #[test]
    fn a_create_row_carries_its_tense_and_the_destination_in_both_modes() {
        let item = item("agent", "x.md", Action::Create, Some(Layer::User));

        let dry = item.row(true);
        assert!(
            dry.contains("would create"),
            "a dry run is prospective: {dry}"
        );
        assert!(
            dry.contains("/home/u/.jack/agents/x.md"),
            "a dry run names where the item would land: {dry}"
        );

        let real = item.row(false);
        assert!(
            real.contains("created"),
            "a real run states what happened: {real}"
        );
        assert!(
            !real.contains("would"),
            "a real run must not be in the conditional: {real}"
        );
        assert!(
            real.contains("/home/u/.jack/agents/x.md"),
            "a real run names the path it wrote: {real}"
        );

        // The path starts in the SAME column in both, so two reports of one item line up.
        let col = |row: &str| row.find("/home/u/.jack").expect("the path is present");
        assert_eq!(
            col(&dry),
            col(&real),
            "the path column must not shift:\n{dry}\n{real}"
        );
    }

    /// #736: an overwrite has a tense too, and `skip`/`refused` do not — neither writes in any mode.
    #[test]
    fn only_the_writing_actions_change_tense() {
        assert_eq!(Action::Overwrite.label(true), "would overwrite");
        assert_eq!(Action::Overwrite.label(false), "overwritten");
        for action in [Action::Skip(SkipReason::AlreadyCurrent), Action::Refused] {
            assert_eq!(
                action.label(true),
                action.label(false),
                "{action:?} is the same event in both modes"
            );
        }
    }

    /// #743: a kept item says what happened to it — the destination on disk was left alone.
    #[test]
    fn a_refused_item_reads_exists_kept() {
        assert_eq!(Action::Refused.label(false), "exists, kept");
        assert_eq!(Action::Refused.label(true), "exists, kept");
    }

    /// #736: the dry run's banner is a whole-block marker; a real run has none.
    #[test]
    fn only_a_dry_run_announces_itself() {
        assert_eq!(Report::header(true), Some(DRY_RUN_HEADER));
        assert_eq!(Report::header(false), None);
        assert!(
            DRY_RUN_HEADER.contains("DRY RUN"),
            "the banner names the mode: {DRY_RUN_HEADER}"
        );
        assert!(
            DRY_RUN_HEADER.contains("nothing will be written"),
            "and promises the read-only property the flag has: {DRY_RUN_HEADER}"
        );
    }

    #[test]
    fn refused_is_not_a_write() {
        let report = Report {
            items: vec![item("agent", "x.md", Action::Refused, Some(Layer::User))],
            notes: Vec::new(),
        };
        assert!(!report.any_write(), "a refusal writes nothing");
        assert!(report.any_refused());
    }

    /// #743: a skill row names the SKILL, not the `SKILL.md` every skill shares — and says which
    /// layer it landed in. Two skills must not render the same row.
    #[test]
    fn a_skill_row_names_the_skill_and_its_layer() {
        let one = item("skill", "herdr-dispatch", Action::Create, Some(Layer::User)).row(false);
        let two = item("skill", "ntfy-notify", Action::Create, Some(Layer::Project)).row(false);

        assert!(one.contains("herdr-dispatch"), "got {one}");
        assert!(one.contains("user"), "the layer is printed: {one}");
        assert!(two.contains("ntfy-notify"), "got {two}");
        assert!(two.contains("project"), "the layer is printed: {two}");
        assert_ne!(one, two, "two skills must not render identically");
    }

    /// #743: skips are collated per category and reason — N findings, ONE row — and the row keeps
    /// the exact count, the named reason, and a pointer to the files.
    #[test]
    fn skips_are_grouped_but_never_bare_counts() {
        let report = Report {
            items: vec![
                item(
                    "skill",
                    "a/SKILL.md.bak-1",
                    Action::Skip(SkipReason::NotTheLiveName),
                    None,
                ),
                item(
                    "skill",
                    "b/SKILL.md.off",
                    Action::Skip(SkipReason::NotTheLiveName),
                    None,
                ),
                item(
                    "skill",
                    "c/SKILL.md.bak-2",
                    Action::Skip(SkipReason::NotTheLiveName),
                    None,
                ),
                item(
                    "skill",
                    "d/SKILL.md.bak-3",
                    Action::Skip(SkipReason::NotTheLiveName),
                    None,
                ),
                item(
                    "skill",
                    "disabled",
                    Action::Skip(SkipReason::StructuralMismatch),
                    None,
                ),
                item("skill", "live", Action::Create, Some(Layer::User)),
            ],
            notes: Vec::new(),
        };

        let rows = report.lines(false);
        let skip_rows: Vec<&String> = rows.iter().filter(|r| r.contains("skip")).collect();
        assert_eq!(
            skip_rows.len(),
            2,
            "one row per (category, reason), not per item:\n{rows:?}"
        );
        assert!(
            skip_rows[0].contains("skipped: 4 backup(s) (not the live name)"),
            "the exact count and the named reason: {}",
            skip_rows[0]
        );
        assert!(
            skip_rows[0].contains("… 1 more"),
            "the examples stop at the cap and say how many were held back: {}",
            skip_rows[0]
        );
        assert!(
            skip_rows[1].contains("structural mismatch"),
            "{}",
            skip_rows[1]
        );
        assert_eq!(
            rows.iter().filter(|r| r.contains("created")).count(),
            1,
            "the live item keeps its own row:\n{rows:?}"
        );
    }

    /// #743: one report, one renderer — the notes come after the rows, in order.
    #[test]
    fn notes_follow_the_rows() {
        let report = Report {
            items: vec![item("hook", "guard.sh", Action::Create, Some(Layer::User))],
            notes: vec!["hooks: copied, NOT ACTIVE".to_string()],
        };
        let rows = report.lines(false);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[0].contains("created"));
        assert!(rows[1].contains("NOT ACTIVE"));
    }
}
