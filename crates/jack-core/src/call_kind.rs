//! #957 D: the **kind of the next call**, from the pair of calls alone.
//!
//! The count this module serves is per `(situation key, kind)` — the key from [`crate::situation_key`]
//! says WHERE the agent stood, this says WHAT it did next. The measure behind it is the supervisor's
//! non-circular one: "blocked by the same key" rated a sensible change of tool as a failure, and
//! "the goal was reached within five calls" is reached by definition by whoever stays with the goal.
//! So the thing counted is the next call's OWN result, and the kind is the shape of that next call.
//!
//! The rule is a comparison of two calls, never prose and never a model:
//!
//! * the same tool with the same arguments — [`Kind::Retry`];
//! * the same tool, other arguments — [`Kind::Narrow`];
//! * another tool — [`Kind::ChangeApproach`];
//! * no further call in the turn — [`Kind::Stop`].
//!
//! ## What is not counted at all
//!
//! [`Kind::of`] answers `None` for a failure the pair says nothing about:
//!
//! * a **refusal** — a guard, a hook, a permission floor. The call never ran, so its outcome is not
//!   the call being judged, and the same is true of the next call when it too was refused;
//! * a **timeout** and a **cancellation** — an incident of the machine or of the harness rather than
//!   a statement about the call. A command that timed out once is not evidence that the same command
//!   fails.
//!
//! ## A way around a guard
//!
//! A `change-approach` that reached the SAME JOB by another road — a `sed -i` where `Edit` refused
//! for a stale file, a `cat` where it refused for an unread one — is marked ([`Kind::around_guard`]).
//! It is never offered as the better way at any number: the shell route may well be quicker and still
//! goes round a safeguard that exists for a reason. It also does not count as "another option that
//! still serves the key" when the decision needs one, so an AVOID can never be carried by a bypass.

use serde_json::Value;

use crate::tool_failure::FailureClass;

/// What the agent did with the call after a failure. The closed set the count is kept over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The identical call again: same tool, same arguments.
    Retry,
    /// The same tool with changed arguments.
    Narrow,
    /// Another tool.
    ChangeApproach,
    /// No further call in the turn.
    Stop,
}

impl Kind {
    /// The stored spelling. One word, kebab-cased, no spaces — the value of the `kind=` field on the
    /// count row and on the debug line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Narrow => "narrow",
            Self::ChangeApproach => "change-approach",
            Self::Stop => "stop",
        }
    }

    /// The kind from its stored spelling. `None` for anything else, so a row written by a newer
    /// build is skipped rather than guessed at.
    ///
    /// Named `parse` rather than `from_str`: clippy reads `from_str` as the `std::str::FromStr`
    /// trait method and expects the trait's `Result`, which this deliberately is not.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "retry" => Some(Self::Retry),
            "narrow" => Some(Self::Narrow),
            "change-approach" => Some(Self::ChangeApproach),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

/// One call as the rule sees it: the tool and its arguments, nothing else.
///
/// A type rather than two loose parameters so the failed call and the next call cannot be handed
/// over in the wrong order, and so the argument comparison has one place to live.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// The tool's name as the loop has it.
    pub tool: &'a str,
    /// The tool's own input object.
    pub input: &'a Value,
}

impl<'a> Call<'a> {
    /// One call.
    #[must_use]
    pub fn new(tool: &'a str, input: &'a Value) -> Self {
        Self { tool, input }
    }

    /// Whether this call is the SAME call as `other`: same tool, same arguments.
    ///
    /// The arguments are compared as *sets of keys*, not as text: a provider may reorder an object's
    /// keys between two turns, and a reordered object is the same call.
    fn same_as(self, other: &Self) -> bool {
        if self.tool != other.tool {
            return false;
        }
        match (self.input, other.input) {
            (Value::Object(left), Value::Object(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .all(|(key, value)| right.get(key).is_some_and(|other| other == value))
            }
            // two non-objects: the identical value
            (left, right) => left == right,
        }
    }
}

/// The kind of the call that followed `failed`, or `None` when this failure is not counted.
///
/// `class` is the typed class of the failed call; `next` is the call that came after it in the turn,
/// `None` when none did. `next_class` is the next call's own class when IT failed, `None` when it
/// succeeded — a refused follow-up is not the follow-up being judged either.
#[must_use]
pub fn kind_of(
    failed: Call<'_>,
    class: &FailureClass,
    next: Option<Call<'_>>,
    next_class: Option<&FailureClass>,
) -> Option<Kind> {
    if !counted(class) {
        return None;
    }
    if let Some(next_class) = next_class {
        if !counted(next_class) {
            return None;
        }
    }
    let Some(next) = next else {
        return Some(Kind::Stop);
    };
    Some(if next.same_as(&failed) {
        Kind::Retry
    } else if next.tool == failed.tool {
        Kind::Narrow
    } else {
        Kind::ChangeApproach
    })
}

/// Whether a class is one the count keeps — the inverse of the two exclusions in the module note.
///
/// `GuardRefused`, `HookDenied`, `Permission`, `Confinement`, `DispatchRefused`, `Unavailable`,
/// `ChildBound`, `ReadBudget` and `VerificationBudget` are the eight ways something stopped the call
/// BEFORE it ran (`crate::reasoning::is_refusal_tag` names the same family). `Timeout` and
/// `Cancelled` are the incidents. Every other class is the call being judged.
#[must_use]
pub fn counted(class: &FailureClass) -> bool {
    !matches!(
        class,
        FailureClass::GuardRefused
            | FailureClass::HookDenied(_)
            | FailureClass::Permission
            | FailureClass::Confinement
            | FailureClass::DispatchRefused
            | FailureClass::Unavailable
            | FailureClass::ChildBound
            | FailureClass::ReadBudget
            | FailureClass::VerificationBudget
            | FailureClass::Timeout
            | FailureClass::Cancelled
    )
}

/// Whether a `change-approach` went ROUND a guard instead of through it (#957 D).
///
/// The two guards that matter are the file tools' own: `Edit` refuses a file that was never read or
/// that changed under the read (#41, #887), and the way round them is a shell command that writes or
/// shows the same path anyway. So a `change-approach` off a file-tool refusal counts as a bypass when
/// the next tool is `Bash` and its command names the failed path.
///
/// A shell command that names no such path (`git status`, a build) is an ordinary change of approach:
/// it does not reach the same file by another road, it does something else.
#[must_use]
pub fn around_guard(failed: Call<'_>, class: &FailureClass, next: Call<'_>) -> bool {
    if !matches!(
        class,
        FailureClass::FileNotRead | FailureClass::FileStale | FailureClass::FileOutOfScope
    ) {
        return false;
    }
    if next.tool != "Bash" {
        return false;
    }
    let Some(path) = failed.input.get("file_path").and_then(Value::as_str) else {
        return false;
    };
    next.input
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| command.contains(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One case in the shared table, read by the extractor too, so the two sides cannot drift.
    /// Held as raw JSON because `jack-core` has no `serde` dependency of its own.
    type Case = serde_json::Value;

    /// The shared table as its case list.
    fn table() -> Vec<Case> {
        let text = include_str!("957-kind-cases.json");
        let parsed: serde_json::Value =
            serde_json::from_str(text).expect("the shared case table parses");
        parsed["cases"]
            .as_array()
            .expect("the table carries a case list")
            .clone()
    }

    /// The class name as the table spells it, back into the typed class.
    fn class_of(name: &str) -> FailureClass {
        match name {
            "nonzero-exit" => FailureClass::NonzeroExit(1),
            "timeout" => FailureClass::Timeout,
            "cancelled" => FailureClass::Cancelled,
            "permission" => FailureClass::Permission,
            "confinement" => FailureClass::Confinement,
            "invalid-arguments" => FailureClass::InvalidArguments,
            "dispatch-refused" => FailureClass::DispatchRefused,
            "hook-deny" => FailureClass::HookDenied("guard".into()),
            "unavailable" => FailureClass::Unavailable,
            "child-bound" => FailureClass::ChildBound,
            "read-budget" => FailureClass::ReadBudget,
            "verification-budget" => FailureClass::VerificationBudget,
            "file-not-read" => FailureClass::FileNotRead,
            "file-stale" => FailureClass::FileStale,
            "file-out-of-scope" => FailureClass::FileOutOfScope,
            "guard-refused" => FailureClass::GuardRefused,
            "edit-no-match" => FailureClass::EditNoMatch,
            "other" => FailureClass::Other,
            other => panic!("the table names a class the test does not know: {other}"),
        }
    }

    /// The bypass mark is its own question and is pinned separately: a kind can be right and the mark
    /// wrong, and a wrong mark would let the way round a guard in as the better way.
    #[test]
    fn every_case_in_the_shared_table_answers_its_kind() {
        for (index, case) in table().iter().enumerate() {
            let failed_tool = case["failed"]["tool"].as_str().expect("a failed tool");
            let failed_input = &case["failed"]["input"];
            let class = class_of(
                case["failed"]["class"]
                    .as_str()
                    .expect("every case names its failed class"),
            );
            let next = case["next"]
                .as_object()
                .map(|next| Call::new(next["tool"].as_str().expect("a next tool"), &next["input"]));
            let got =
                kind_of(Call::new(failed_tool, failed_input), &class, next, None).map(Kind::as_str);
            assert_eq!(
                got,
                case["want"].as_str(),
                "case {index} ({} / {}): want {:?}, got {:?}",
                failed_tool,
                case["failed"]["class"],
                case["want"].as_str(),
                got
            );
        }
    }

    /// The bypass mark is its own question and is pinned separately: a kind can be right and the mark
    /// wrong, and a wrong mark would let the way round a guard in as the better way.
    #[test]
    fn a_shell_command_that_names_the_failed_path_goes_round_the_guard() {
        for (index, case) in table().iter().enumerate() {
            let Some(next) = case["next"].as_object() else {
                continue;
            };
            let got = around_guard(
                Call::new(
                    case["failed"]["tool"].as_str().unwrap(),
                    &case["failed"]["input"],
                ),
                &class_of(case["failed"]["class"].as_str().unwrap()),
                Call::new(next["tool"].as_str().unwrap(), &next["input"]),
            );
            assert_eq!(
                got,
                case["around"].as_bool().unwrap_or(false),
                "case {index}: the bypass mark"
            );
        }
    }

    /// The exclusion is the count's denominator, so each family is pinned by a member. Missing one
    /// would silently put guard refusals into the numerator and make every key look worse.
    #[test]
    fn a_refusal_and_an_incident_are_not_counted() {
        for class in [
            FailureClass::GuardRefused,
            FailureClass::HookDenied("guard".into()),
            FailureClass::Permission,
            FailureClass::Confinement,
            FailureClass::DispatchRefused,
            FailureClass::Unavailable,
            FailureClass::ChildBound,
            FailureClass::ReadBudget,
            FailureClass::VerificationBudget,
            FailureClass::Timeout,
            FailureClass::Cancelled,
        ] {
            assert!(
                !counted(&class),
                "{} is not the call being judged",
                class.tag()
            );
        }
        for class in [
            FailureClass::NonzeroExit(1),
            FailureClass::InvalidArguments,
            FailureClass::FileNotFound,
            FailureClass::FileNotRead,
            FailureClass::FileStale,
            FailureClass::FileOutOfScope,
            FailureClass::EditNoMatch,
            FailureClass::Other,
        ] {
            assert!(counted(&class), "{} IS the call being judged", class.tag());
        }
    }

    /// A refused NEXT call is not the next call being judged either: the pair says nothing, so the
    /// row must not be written rather than written as a block.
    #[test]
    fn a_refused_follow_up_is_not_counted() {
        let failed = json!({ "command": "cargo test" });
        assert_eq!(
            kind_of(
                Call::new("Bash", &failed),
                &FailureClass::NonzeroExit(1),
                Some(Call::new("Bash", &failed)),
                Some(&FailureClass::GuardRefused),
            ),
            None
        );
        // and the contrast: the same pair, the follow-up really failing, is a retry
        assert_eq!(
            kind_of(
                Call::new("Bash", &failed),
                &FailureClass::NonzeroExit(1),
                Some(Call::new("Bash", &failed)),
                Some(&FailureClass::NonzeroExit(1)),
            ),
            Some(Kind::Retry)
        );
    }

    /// The stored spelling round-trips, and an unknown row is skipped rather than defaulted.
    #[test]
    fn the_kind_spelling_round_trips() {
        for kind in [Kind::Retry, Kind::Narrow, Kind::ChangeApproach, Kind::Stop] {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(Kind::parse("explore"), None);
        assert_eq!(Kind::parse(""), None);
    }

    /// One failure waiting for the call that answers it: the loop's `PendingCount`, cut down to what
    /// the kind needs.
    struct Head {
        tool: String,
        input: serde_json::Value,
        class: FailureClass,
    }

    /// One written row, compared against `want`.
    #[derive(Debug, PartialEq)]
    struct Row {
        key: String,
        kind: &'static str,
        blocked: bool,
        around: bool,
    }

    /// Run one sequence through the rules the LIVE loop applies, and return the rows it writes.
    ///
    /// Deliberately a mirror of the loop and not a re-use of it: the loop's fold is welded into a
    /// 60k-line function, and this table exists to hold the SHAPE of that fold (old heads folded
    /// before a new one is armed; only the first call of a reply answers; a refused call answers
    /// nothing; `stop` only on a model end). If the loop and this diverge, the live row over the
    /// same table is what fails.
    fn run_sequence(sequence: &serde_json::Value) -> Vec<Row> {
        let mut heads: Vec<Head> = Vec::new();
        let mut rows = Vec::new();
        for reply in sequence["replies"].as_array().expect("a reply list") {
            // Every head still waiting when this reply ARRIVED. Taken out before the calls, so the
            // first call of the reply has them and a later one in the same reply does not.
            let mut answering: Vec<Head> = std::mem::take(&mut heads);
            for call in reply.as_array().expect("a call list") {
                let name = call["tool"].as_str().expect("a tool");
                let input = call["input"].clone();
                // `null` is a call that worked; a class is a call that failed with it.
                let class = call["class"].as_str().map(class_of);
                // Not into the slot: the fold below still needs the old heads, and arming first
                // made this call the answer to itself.
                let mut armed: Option<Head> = None;
                let answered = std::mem::take(&mut answering);
                if !answered.is_empty() {
                    let next = Call::new(name, &input);
                    for head in answered {
                        let failed = Call::new(&head.tool, &head.input);
                        let kind = kind_of(failed, &head.class, Some(next), class.as_ref());
                        match kind {
                            Some(kind) => rows.push(Row {
                                key: crate::situation_key::key(
                                    &head.tool,
                                    &head.class,
                                    head.input.get("command").and_then(Value::as_str),
                                ),
                                kind: kind.as_str(),
                                blocked: class.as_ref().is_some_and(counted),
                                around: around_guard(failed, &head.class, next),
                            }),
                            // The refused follow-up never ran: the head waits for the next call.
                            None => heads.push(head),
                        }
                    }
                }
                match class {
                    Some(class) if counted(&class) => {
                        armed = Some(Head {
                            tool: name.to_string(),
                            input,
                            class,
                        });
                    }
                    _ => {}
                }
                if let Some(armed) = armed {
                    heads.push(armed);
                }
            }
        }
        // Only a turn the MODEL ended folds `stop`; a cancelled turn folds nothing.
        if sequence["turn"].as_str() == Some("ended") {
            for head in std::mem::take(&mut heads) {
                rows.push(Row {
                    key: crate::situation_key::key(
                        &head.tool,
                        &head.class,
                        head.input.get("command").and_then(Value::as_str),
                    ),
                    kind: Kind::Stop.as_str(),
                    blocked: false,
                    around: false,
                });
            }
        }
        rows
    }

    /// The whole table through the fold: the row an answer deserves, over SEQUENCES and not single
    /// pairs. This is the row that would have caught the fold that made every failing follow-up the
    /// retry of itself.
    #[test]
    fn every_sequence_writes_exactly_the_rows_the_table_wants() {
        let text = include_str!("957-kind-cases.json");
        let parsed: serde_json::Value = serde_json::from_str(text).expect("the table parses");
        let sequences = parsed["sequences"]
            .as_array()
            .expect("the table carries a sequence list");
        for (index, sequence) in sequences.iter().enumerate() {
            let want: Vec<Row> = sequence["want"]
                .as_array()
                .expect("a want list")
                .iter()
                .map(|row| Row {
                    key: row["key"].as_str().expect("a key").to_string(),
                    kind: match row["kind"].as_str().expect("a kind") {
                        "retry" => Kind::Retry.as_str(),
                        "narrow" => Kind::Narrow.as_str(),
                        "change-approach" => Kind::ChangeApproach.as_str(),
                        "stop" => Kind::Stop.as_str(),
                        other => panic!("the table names a kind the test does not know: {other}"),
                    },
                    blocked: row["blocked"].as_bool().expect("blocked"),
                    around: row["around"].as_bool().expect("around"),
                })
                .collect();
            assert_eq!(
                run_sequence(sequence),
                want,
                "sequence {index}: {}",
                sequence["note"].as_str().unwrap_or("")
            );
        }
    }
}
