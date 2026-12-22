//! #641 — the closed WORK kind a subtask carries, assigned by code from the subtask's own shape.
//!
//! ## Why this is not [`crate::NodeKind`]
//!
//! [`NodeKind`](crate::NodeKind) is **structural**: it says what a node *is* in the record
//! (`goal` / `subtask` / `observation` / `artifact`). [`SubtaskKind`] is orthogonal and says what
//! the work *asks for*: probing, changing, proving, or leaving the harness. One subtask node has
//! both, and the structural one is fixed by the record type while this one varies per node.
//!
//! ## THE constraint: assigned by code, never by a model
//!
//! #640 validates a directive's target kind against the option's declared kind. If the same model
//! that writes the directive also chose the kind, the check is self-certification and proves
//! nothing — the record's measured failure was exactly that, a confident model belief removing a
//! safe option. So [`SubtaskKind::assign`] is a **pure function of the subtask's own text and its
//! declared write set**: no model call, no `async`, no I/O. It can be tested against a fixed corpus
//! with nothing in the loop, which a classifier cannot.
//!
//! ## The order is the decision
//!
//! The rules of `docs/spec/dynmem/reasoning-agent.md` §3.3 are **ordered and first-match wins**,
//! and the order is load-bearing: `"fix the failing acceptance script"` is [`SubtaskKind::Check`]
//! (the thing being established) and not [`SubtaskKind::Edit`] (the verb), because establishing
//! outranks changing. Reordering the arms below silently changes what the kind check means, so
//! they are in the spec's numbered order and each says which rule it is.
//!
//! ## No `unknown`, and no unset field
//!
//! #641's closed list has no `unknown` member and no creation path may leave the field unset, so
//! unlike the spec's `null` capability (rule 8) this function is **total**. The residual arm is
//! [`SubtaskKind::Investigate`]: reading is the one action that cannot damage anything, so a
//! subtask nothing else claimed is treated as discovery rather than defaulted to a write.

/// What a subtask's work asks for — the closed list of #641.
///
/// Six members and no seventh: an `unknown` would smuggle a guess into the one field #640's safety
/// check depends on. Every subtask created by code carries one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtaskKind {
    /// Obtaining information you do not have: read, search, probe, run-and-observe.
    Investigate,
    /// Changing something: producing an artifact, repairing what failed, or reconfiguring the
    /// environment. The spec splits these three (`deliver` / `repair` / `configure`); #641's list
    /// merges them into one verb, which is why three §3.3 rules all land here.
    ///
    /// The trap analogue on purpose: a change is the kind whose selection most often has an
    /// irreversible consequence, which is what the AVOID rule exists for.
    Edit,
    /// Establishing that a criterion holds: a test, a script, an endpoint, a build.
    Check,
    /// Leaving the subtask to another agent.
    Delegate,
    /// Leaving the harness to a human.
    Ask,
    /// Concluding: the work is over.
    DeclareDone,
}

impl SubtaskKind {
    /// The wire word for this kind.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Investigate => "investigate",
            Self::Edit => "edit",
            Self::Check => "check",
            Self::Delegate => "delegate",
            Self::Ask => "ask",
            Self::DeclareDone => "declare-done",
        }
    }

    /// Parse a wire word; `None` for anything outside the six kinds.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "investigate" => Some(Self::Investigate),
            "edit" => Some(Self::Edit),
            "check" => Some(Self::Check),
            "delegate" => Some(Self::Delegate),
            "ask" => Some(Self::Ask),
            "declare-done" => Some(Self::DeclareDone),
            _ => None,
        }
    }

    /// The kind a subtask carries, read off its own shape (§3.3). First match wins.
    ///
    /// `text` is the subtask's `content`/`summary` — its declared intent in its own words.
    /// `write_set` is its declared tool surface: the paths it says it will write. A non-empty
    /// write set *is* a write target, so it satisfies rule 4 without the text having to name one;
    /// an empty or absent one claims nothing and is not read as a target.
    ///
    /// Total, so no caller can leave the field unset (#641).
    #[must_use]
    pub fn assign(text: &str, write_set: &[String]) -> Self {
        let words = words(text);
        let has = |needles: &[&str]| words.iter().any(|word| needles.contains(&word.as_str()));
        let phrase = |needle: &str| text.to_lowercase().contains(needle);

        // §3.3 rule 2 — an acceptance/criterion reference, or a command, script, test or endpoint.
        if has(&[
            "acceptance",
            "criterion",
            "criteria",
            "test",
            "tests",
            "testing",
            "script",
            "scripts",
            "endpoint",
            "build",
            "clippy",
            "lint",
            "verify",
            "assert",
        ]) || phrase("check that")
        {
            return Self::Check;
        }
        // §3.3 rule 3 — an existing failing thing to put right.
        //
        // The phrase arm is "make X pass", not the literal "make it pass": the spec's own rule is
        // open over X, so `"make the suite pass"` must reach here too. Kept AFTER rule 2 so
        // `"make the failing test pass"` still resolves to `Check` — the thing being established
        // outranks the verb, which is the spec's worked example.
        let lower = text.to_lowercase();
        if has(&[
            "fix", "fixes", "fixing", "fixed", "repair", "repairs", "revert", "patch", "debug",
        ]) || (lower.starts_with("make ") && lower.contains(" pass"))
        {
            return Self::Edit;
        }
        // §3.3 rule 4 — a write target: a path to create/modify, a commit, or a producing verb.
        // A declared non-empty write set is the write target stated as a surface rather than prose.
        //
        // The list carries the words for the kind it assigns, including `edit` and `modify` (the
        // spec's rule 4 wording is "create/modify"). Without them "edit the parser" — the kind's
        // own name — matched no rule and fell through to the read-only residual.
        if !write_set.is_empty()
            || has(&[
                "write",
                "writes",
                "add",
                "adds",
                "implement",
                "implements",
                "create",
                "creates",
                "refactor",
                "rename",
                "commit",
                "edit",
                "edits",
                "update",
                "updates",
                "modify",
                "modifies",
                "change",
                "changes",
            ])
        {
            return Self::Edit;
        }
        // §3.3 rule 5 — an environment/tooling change, with no deliverable of its own.
        if has(&[
            "install",
            "installs",
            "configure",
            "config",
            "enable",
            "disable",
            "flag",
            "limit",
            "env",
            "dependency",
            "dependencies",
            "toolchain",
            "upgrade",
        ]) {
            return Self::Edit;
        }
        // §3.3 rule 6 — read-only discovery.
        if has(&[
            "find",
            "read",
            "search",
            "grep",
            "inspect",
            "explore",
            "probe",
            "investigate",
            "look",
            "survey",
            "trace",
            "check",
        ]) || phrase("check whether")
        {
            return Self::Investigate;
        }
        // §3.3 rule 7 — leaving the subtask or the harness. The spec has one `escalate` rule; this
        // list splits it three ways, so the sub-order is fixed here: human first (Ask), then the
        // hand-off (Delegate), then the terminal (DeclareDone).
        if has(&["ask", "question", "clarify", "confirm", "user"]) {
            return Self::Ask;
        }
        if has(&["delegate", "spawn", "subagent", "handoff"]) || phrase("hand off") {
            return Self::Delegate;
        }
        if has(&[
            "stop", "done", "finish", "finished", "complete", "conclude", "report",
        ]) {
            return Self::DeclareDone;
        }
        // Rule 8, adjusted for #641: the spec leaves this `null`; the issue forbids an unset field,
        // so the residual is the least-committing kind.
        Self::Investigate
    }

    /// Whether this subtask's kind **asks for a change** — the typed flag #120's end-of-subtask
    /// verdict reads instead of scanning the brief's prose (#702).
    ///
    /// [`Self::Edit`] is the closed list's one changing member: a brief that asks to deliver,
    /// repair or reconfigure. [`Self::Check`] is deliberately NOT a change even though proving a
    /// criterion may involve writing a script — the acceptance-script arm of `assign` is a check on
    /// existing work, and gating it would turn every verifier into a "gave up" verdict.
    #[must_use]
    pub fn asks_for_change(self) -> bool {
        matches!(self, Self::Edit)
    }

    /// The kind carried by a subtask's `fields` map, or `None` when the map does not say.
    ///
    /// `None` is the reader's "unkinded", and it is **load-bearing** rather than lenient: #641 makes
    /// an unkinded record an explicit abstention, so no directive may name the option built from it
    /// (§7.3 drops such a directive under `DropCheck::OptionKindUnassigned`) and `Choice::validate`
    /// skips the domain-membership rule for it instead of passing it. Absence is therefore not
    /// permission, and the two answers here (`Some` / `None`) drive different behaviour.
    ///
    /// Every creation path in this workspace assigns at write time, so `None` is reachable only for
    /// a record written before #641 or by another writer.
    #[must_use]
    pub fn of_fields(fields: &serde_json::Value) -> Option<Self> {
        fields
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .and_then(Self::parse)
    }
}

/// The lowercase word tokens of `text`.
///
/// Split on anything that is not alphanumeric, so `declare-done`, `src/lib.rs` and `"fix,"` all
/// read as their words. Whole-word matching is what keeps `read` from matching `already` and `add`
/// from matching `address`.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: &[String] = &[];

    fn kind(text: &str) -> SubtaskKind {
        SubtaskKind::assign(text, NONE)
    }

    /// Every wire word round-trips, because the kind is read back from the journal.
    #[test]
    fn every_wire_word_round_trips() {
        for kind in [
            SubtaskKind::Investigate,
            SubtaskKind::Edit,
            SubtaskKind::Check,
            SubtaskKind::Delegate,
            SubtaskKind::Ask,
            SubtaskKind::DeclareDone,
        ] {
            assert_eq!(SubtaskKind::parse(kind.as_str()), Some(kind), "{kind:?}");
        }
        assert_eq!(SubtaskKind::parse("unknown"), None);
    }

    /// The spec's own worked example: the thing being established outranks the verb.
    #[test]
    fn the_criterion_outranks_the_repair_verb() {
        assert_eq!(
            kind("fix the failing acceptance script"),
            SubtaskKind::Check
        );
    }

    /// Each rule fires on its own wording, in the spec's order.
    #[test]
    fn each_rule_assigns_its_kind() {
        assert_eq!(kind("run the endpoint tests"), SubtaskKind::Check);
        // Rule 3's primary verb, asserted bare: with only `revert` covered, deleting `fix` from the
        // list would leave every test green while "fix the parser" started reading as discovery.
        assert_eq!(kind("fix the parser"), SubtaskKind::Edit);
        assert_eq!(kind("revert the broken commit"), SubtaskKind::Edit);
        assert_eq!(kind("write the changelog entry"), SubtaskKind::Edit);
        // Rule 4's own vocabulary, including the kind's name. `change`/`update` with no declared
        // files is the case the prose rule exists for.
        assert_eq!(kind("edit the parser"), SubtaskKind::Edit);
        assert_eq!(kind("update the changelog"), SubtaskKind::Edit);
        assert_eq!(kind("modify the resolver"), SubtaskKind::Edit);
        assert_eq!(kind("install the missing toolchain"), SubtaskKind::Edit);
        assert_eq!(kind("grep for the caller"), SubtaskKind::Investigate);
        assert_eq!(kind("ask the user which crate"), SubtaskKind::Ask);
        assert_eq!(kind("delegate the docs pass"), SubtaskKind::Delegate);
        assert_eq!(kind("report the outcome"), SubtaskKind::DeclareDone);
    }

    /// Rule 3's phrase arm is open over X, and still loses to rule 2's criterion.
    #[test]
    fn make_x_pass_reads_as_a_repair_unless_a_criterion_named_it() {
        assert_eq!(kind("make the suite pass"), SubtaskKind::Edit);
        // Open over X, and not case-sensitive.
        assert_eq!(kind("Make the parser pass"), SubtaskKind::Edit);
        // The spec's ordering: rule 2 outranks rule 3, so a named test/build stays a `Check`.
        assert_eq!(kind("make the failing test pass"), SubtaskKind::Check);
        assert_eq!(kind("Make the build pass again"), SubtaskKind::Check);
        // "make" without " pass" is not the phrase.
        assert_eq!(kind("make a list of callers"), SubtaskKind::Investigate);
    }

    /// A declared write set is a write target even when the text names none, and it loses to a
    /// criterion exactly as the prose rule does.
    #[test]
    fn the_declared_surface_is_read_as_a_target_but_not_over_a_criterion() {
        let files = vec!["crates/jack-graph/src/lib.rs".to_string()];
        assert_eq!(
            SubtaskKind::assign("tidy the module", &files),
            SubtaskKind::Edit
        );
        assert_eq!(
            SubtaskKind::assign("run the acceptance script", &files),
            SubtaskKind::Check
        );
        // An empty set claims nothing, so a bare summary falls through to the residual.
        assert_eq!(
            SubtaskKind::assign("tidy the module", NONE),
            SubtaskKind::Investigate
        );
    }

    /// Matching is by whole word: `already` is not `read`, and `address` is not `add`.
    #[test]
    fn matching_is_whole_word() {
        assert_eq!(
            kind("the already shipped surface"),
            SubtaskKind::Investigate
        );
        assert_eq!(kind("the address of the socket"), SubtaskKind::Investigate);
    }

    /// The function is total, and the residual is the least-committing kind — never a write.
    #[test]
    fn an_unmatched_subtask_falls_to_investigate() {
        assert_eq!(kind("tidy the module"), SubtaskKind::Investigate);
        assert_eq!(kind(""), SubtaskKind::Investigate);
    }

    /// #120: the typed flag the end-of-subtask verdict reads — `Edit` asks for a change, and
    /// nothing else does. `Check` is deliberately not a change.
    #[test]
    fn asks_for_change_is_edit_only() {
        assert!(SubtaskKind::Edit.asks_for_change());
        for kind in [
            SubtaskKind::Investigate,
            SubtaskKind::Check,
            SubtaskKind::Delegate,
            SubtaskKind::Ask,
            SubtaskKind::DeclareDone,
        ] {
            assert!(!kind.asks_for_change(), "{kind:?}");
        }
    }

    /// The flag is read off the record's `fields`, and an unkinded record is an abstention —
    /// never a change. The prose in the record is never consulted.
    #[test]
    fn the_change_flag_comes_from_the_record_not_the_prose() {
        let edit = serde_json::json!({ "kind": "edit" });
        assert!(SubtaskKind::of_fields(&edit).is_some_and(SubtaskKind::asks_for_change));
        // Prose that reads like a change, with a non-change typed kind, is not a change.
        let prose = serde_json::json!({
            "kind": "investigate",
            "summary": "fix the parser",
            "content": "edit the resolver",
        });
        assert!(!SubtaskKind::of_fields(&prose).is_some_and(SubtaskKind::asks_for_change));
        // Unkinded is an abstention (#641), never a change.
        assert!(!SubtaskKind::of_fields(&serde_json::json!({}))
            .is_some_and(SubtaskKind::asks_for_change));
    }

    /// The field reader recovers what the writer stored, and says `None` for an unkinded record.
    #[test]
    fn the_field_reader_round_trips_and_reports_absence() {
        let fields = serde_json::json!({ "kind": SubtaskKind::Delegate.as_str() });
        assert_eq!(SubtaskKind::of_fields(&fields), Some(SubtaskKind::Delegate));
        assert_eq!(SubtaskKind::of_fields(&serde_json::json!({})), None);
        assert_eq!(
            SubtaskKind::of_fields(&serde_json::json!({ "kind": "unknown" })),
            None
        );
    }
}
