//! The import report: what each item would do, or did (spec §3.4, §3.5).
//!
//! One report type serves `--dry-run` and a real run, so the dry run's answer and the real run's
//! actions are computed by the same code — a dry run that predicts something else is a bug, not a
//! summary.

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
    /// The destination existed and `--force` was not given. Never written.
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
}

impl SkipReason {
    /// The word the report prints.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::NotTheLiveName => "not the live name",
            Self::StructuralMismatch => "structural mismatch",
            Self::AlreadyCurrent => "already current",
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
    /// `skip` and `refused` carry no tense because neither is a write in any mode: `skip` means
    /// the item was passed over and `refused` means it was left alone for want of `--force`.
    #[must_use]
    pub fn label(self, dry_run: bool) -> &'static str {
        match (self, dry_run) {
            (Self::Create, true) => "would create",
            (Self::Create, false) => "created",
            (Self::Overwrite, true) => "would overwrite",
            (Self::Overwrite, false) => "overwritten",
            (Self::Skip(_), _) => "skip",
            (Self::Refused, _) => "refused",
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
}

/// The width of the action column.
///
/// Wide enough for the longest word either tense prints — `would overwrite` (15) — so the path
/// stays in one column in a dry run and a real run of the SAME item, which is what makes the two
/// reports comparable line for line.
const ACTION_COL: usize = 17;

impl ItemReport {
    /// Render one row: `category  action  path  (reason)`.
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
        match self.action {
            Action::Skip(reason) => format!(
                "{:<8} {:<width$} {} ({})",
                self.category,
                label,
                path.display(),
                reason.label(),
                width = ACTION_COL
            ),
            _ => format!(
                "{:<8} {:<width$} {}",
                self.category,
                label,
                path.display(),
                width = ACTION_COL
            ),
        }
    }
}

/// The whole run.
#[derive(Debug, Default)]
pub struct Report {
    /// Every item, in the order the walk produced it.
    pub items: Vec<ItemReport>,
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

    /// Whether any item would write, or did.
    #[must_use]
    pub fn any_write(&self) -> bool {
        self.items
            .iter()
            .any(|i| matches!(i.action, Action::Create | Action::Overwrite))
    }

    /// Whether a write was refused for want of `--force`.
    #[must_use]
    pub fn any_refused(&self) -> bool {
        self.items.iter().any(|i| i.action == Action::Refused)
    }

    /// The paths of every refused destination, for the stderr message (§3.5).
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

    #[test]
    fn a_skipped_row_names_its_reason() {
        let item = ItemReport {
            category: "skill",
            source: PathBuf::from("/src/skills/burp-api/SKILL.md.off"),
            destination: PathBuf::from("/home/u/.jack/skills/burp-api/SKILL.md"),
            action: Action::Skip(SkipReason::NotTheLiveName),
        };
        let row = item.row(false);
        assert!(row.starts_with("skill    skip"));
        assert!(row.ends_with("(not the live name)"), "got {row}");
    }

    /// #736: the same item reads `would create <path>` on a dry run and `created <path>` on the
    /// run that did it — and the PATH is in both, so a dry run tells the operator where it lands.
    #[test]
    fn a_create_row_carries_its_tense_and_the_destination_in_both_modes() {
        let item = ItemReport {
            category: "agent",
            source: PathBuf::from("/src/agents/x.md"),
            destination: PathBuf::from("/home/u/.jack/agents/x.md"),
            action: Action::Create,
        };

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
            items: vec![ItemReport {
                category: "agent",
                source: PathBuf::from("/src/agents/x.md"),
                destination: PathBuf::from("/home/u/.jack/agents/x.md"),
                action: Action::Refused,
            }],
        };
        assert!(!report.any_write(), "a refusal writes nothing");
        assert!(report.any_refused());
    }
}
