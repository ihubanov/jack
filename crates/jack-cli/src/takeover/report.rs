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
    /// The word the report prints.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Overwrite => "overwrite",
            Self::Skip(_) => "skip",
            Self::Refused => "refused",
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

impl ItemReport {
    /// Render one row: `category  action  path  (reason)`.
    ///
    /// A `skip` has no destination — nothing was planned to land — so its row names the SOURCE
    /// path. Printing the empty destination it never had would tell a caller nothing about which
    /// file was passed over.
    #[must_use]
    pub fn row(&self) -> String {
        let path = match self.action {
            Action::Skip(_) => &self.source,
            _ => &self.destination,
        };
        match self.action {
            Action::Skip(reason) => format!(
                "{:<8} {:<10} {} ({})",
                self.category,
                self.action.label(),
                path.display(),
                reason.label()
            ),
            _ => format!(
                "{:<8} {:<10} {}",
                self.category,
                self.action.label(),
                path.display()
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

impl Report {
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
        let row = item.row();
        assert!(row.starts_with("skill    skip"));
        assert!(row.ends_with("(not the live name)"), "got {row}");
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
