//! The SAGE client **response** shapes and the recall empty-vs-broken discriminator
//! (spec `docs/spec/sage/sage-client.md` §2.2/§2.3/§3.2; fixture
//! `sage-recall-envelope.json`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The marker emitted into rendered recall context **iff data exists**.
///
/// It appears for [`RecallOutcome::Records`] and [`RecallOutcome::Withheld`]; it is **absent**
/// for [`RecallOutcome::Empty`]. A caller (or gate) that greps for it is asserting "the node
/// has data for this query", never mistaking an empty store for a broken one.
pub const MEMORY_SENTINEL: &str = "[[SAGE:MEMORY]]";

/// The per-row status token: `<status>` carried as a machine-stable token on every rendered
/// recall row.
///
/// #499: the gate's held-row guard used to key on the English prose `[HELD FOR REVIEW`, which
/// coupled `ops/fresh-node-activation-gate.sh` to a user-facing sentence: a reword of either side
/// silently disabled the guard, and — worse — silently *enabled* it in the wrong direction.
/// This token is the machine-stable half. The wording may be rewritten freely
/// ([`HELD_FOR_REVIEW_PROSE`] is the only place it lives) while a gate that keys on this token
/// keeps classifying rows correctly.
///
/// **Why every row, not just held ones.** A held-only marker makes the guard fail *open*: a row
/// with no marker is indistinguishable from a committed row, so dropping the marker would turn a
/// held row into a counted durable store — the exact false green #499 exists to prevent. Carrying
/// the status positively on every row means "no status token" is *unproven*, and an unproven row
/// is not a durable store. Removal therefore REDs, as the issue requires.
///
/// The shape mirrors [`MEMORY_SENTINEL`] on purpose: both are tokens a reader can grep and a gate
/// can compare, never prose.
#[must_use]
pub fn status_token(status: &str) -> String {
    format!("[[SAGE:STATUS:{status}]]")
}

/// The human wording in front of a held row's status.
///
/// #499: this is the ONLY place the sentence lives. Nothing may key a decision on it — a gate that
/// did would break silently the moment it was reworded, which is exactly the defect #499 names.
/// Change this string freely; [`status_token`] is what carries meaning.
pub const HELD_FOR_REVIEW_PROSE: &str = "HELD FOR REVIEW";

/// One SAGE memory record (spec §2.3; fixture `sage-recall-envelope.json`).
///
/// The full `status` and `source_kind` enumerations are **OPEN** in the spec, so those fields
/// are held as [`String`] rather than guessed enums.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecord {
    /// UUID string.
    pub memory_id: String,
    /// The stored text.
    pub content: String,
    /// Confidence float.
    pub confidence: f64,
    /// Memory tier (`fact`|`observation`|`inference`|`task`; held as a string — §2.3).
    #[serde(rename = "type")]
    pub memory_type: String,
    /// Domain tag.
    pub domain: String,
    /// (`committed`|`proposed`|`deprecated`; held as a string — §2.3/§7).
    pub status: String,
    /// RFC3339 creation time.
    pub created_at: String,
    /// 64-hex content hash.
    pub content_hash: String,
    /// 64-hex submitting-agent id.
    pub submitting_agent: String,
    /// Corroboration count.
    pub corroboration_count: i64,
    /// Challenge count.
    pub challenge_count: i64,
    /// (`local_native`|…; held as a string — §2.3/§7).
    pub source_kind: String,
    /// Whether the record originated on a foreign node.
    pub foreign: bool,
    /// Classification integer.
    pub classification: i64,
    /// Trust string (observed empty).
    pub trust: String,
    /// Whether evidence counts are available.
    pub evidence_counts_available: bool,
}

/// The `sage_recall` response envelope (spec §2.2; captured live).
///
/// `memories` are **ranked by array position only** — no per-record similarity score exists
/// (§2.3, OPEN). `confidence_floor` is the node's floor; the count it hid is
/// `hidden_by_confidence_floor`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecallEnvelope {
    /// The ranked results (position = rank; the ordering rule is OPEN, §2.3).
    #[serde(default)]
    pub memories: Vec<MemoryRecord>,
    /// Number **returned**.
    pub total_count: i64,
    /// The node's floor; records below it are withheld.
    pub confidence_floor: f64,
    /// Matched-but-withheld count.
    #[serde(default)]
    pub hidden_by_confidence_floor: i64,
    /// Human note when records were withheld.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_note: Option<String>,
    /// (`semantic_only`|…; held as a string — the full enum is OPEN, §7).
    #[serde(default)]
    pub recall_mode: String,
    /// True when recall ran on the text (`keyword_only`) **lane**. This is a *lane* property, not
    /// a failure: `wire.rs`'s `RecallLane::semantic_degraded` is `lane == Keyword` and is set on
    /// the **success** path, so a healthy node with no semantic embedder (a `hash` embedding
    /// space) reports it too.
    #[serde(default)]
    pub semantic_degraded: bool,
    /// True **iff the query did not run at all** — the `#345` degraded arm. This is the failure
    /// signal, deliberately separate from [`semantic_degraded`](Self::semantic_degraded): a
    /// hash-lane node answers normally, whereas the `#345` arm never reached the index. Keying
    /// the "DEGRADED" wording on the lane flag alone told a healthy hash-lane store that its
    /// answer meant nothing, which is false — the text lane did search (#603).
    ///
    /// Serialised **only when true**, so a healthy recall's wire bytes are unchanged and the key
    /// appears exactly when it carries information.
    #[serde(default, skip_serializing_if = "is_false")]
    pub query_failed: bool,
    /// Why these results are **RRF-ordered rather than reranker-ordered** (#451), when the
    /// client could witness it. `None` means either the reranker finished or there was nothing
    /// to witness; it is never set from a guess. The note is appended to
    /// [`RecallOutcome::render`] so a fallback is visible in the turn, not only under `--debug`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerank_note: Option<String>,
}

/// `skip_serializing_if` target for [`RecallEnvelope::query_failed`]: a healthy recall omits the
/// key entirely, so the field only appears when the query really did not run.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Why a recall returned what it did — the explicit empty-vs-broken signal (see crate docs).
///
/// A **broken** call never reaches here: it is an [`SageError`](crate::SageError). This enum
/// only classifies a *successful* round-trip, so "no rows" can never be confused with
/// "no answer".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RecallOutcome {
    /// The node returned at least one memory — data **exists**.
    Records {
        /// The full envelope.
        envelope: RecallEnvelope,
    },
    /// The node answered, returned **no** memories, but reported matches it withheld below its
    /// confidence floor — data **exists**, the caller just cannot see it at this confidence.
    Withheld {
        /// The full envelope (its `filter_note` explains the withholding).
        envelope: RecallEnvelope,
    },
    /// The node answered and returned nothing **and** withheld nothing — no data exists for
    /// this query. Distinct from a broken recall.
    Empty {
        /// The full envelope (zero memories, zero hidden).
        envelope: RecallEnvelope,
    },
}

/// The coarse recall status, for callers that do not need the envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallStatus {
    /// Memories were returned.
    Records,
    /// Data exists but was withheld below the confidence floor.
    Withheld,
    /// No data exists for the query.
    Empty,
}

impl RecallOutcome {
    /// Classify an envelope (spec §2.2): records → [`RecallOutcome::Records`]; nothing returned
    /// but `hidden_by_confidence_floor > 0` → [`RecallOutcome::Withheld`]; otherwise
    /// [`RecallOutcome::Empty`].
    #[must_use]
    pub fn from_envelope(envelope: RecallEnvelope) -> Self {
        if !envelope.memories.is_empty() {
            Self::Records { envelope }
        } else if envelope.hidden_by_confidence_floor > 0 {
            Self::Withheld { envelope }
        } else {
            Self::Empty { envelope }
        }
    }

    /// The full envelope, regardless of variant.
    #[must_use]
    pub fn envelope(&self) -> &RecallEnvelope {
        match self {
            Self::Records { envelope } | Self::Withheld { envelope } | Self::Empty { envelope } => {
                envelope
            }
        }
    }

    /// The full envelope, mutable — the seam for facts derived **after** the round-trip that the
    /// node cannot report, such as the client-side rerank witness (#451).
    pub fn envelope_mut(&mut self) -> &mut RecallEnvelope {
        match self {
            Self::Records { envelope } | Self::Withheld { envelope } | Self::Empty { envelope } => {
                envelope
            }
        }
    }

    /// The coarse status.
    #[must_use]
    pub fn status(&self) -> RecallStatus {
        match self {
            Self::Records { .. } => RecallStatus::Records,
            Self::Withheld { .. } => RecallStatus::Withheld,
            Self::Empty { .. } => RecallStatus::Empty,
        }
    }

    /// Whether the node holds data for this query — returned ([`Records`](Self::Records)) **or**
    /// withheld ([`Withheld`](Self::Withheld)). This is the "store is not empty" signal; it is
    /// `false` only for a genuine [`Empty`](Self::Empty).
    #[must_use]
    pub fn has_data(&self) -> bool {
        matches!(self, Self::Records { .. } | Self::Withheld { .. })
    }

    /// The non-empty sentinel — `Some` **iff** [`has_data`](Self::has_data). A gate can assert
    /// `sentinel().is_some()` to prove the recall was not vacuous.
    #[must_use]
    pub fn sentinel(&self) -> Option<&'static str> {
        self.has_data().then_some(MEMORY_SENTINEL)
    }

    /// The **degradation reason** this answer carries — `Some` **iff** the node reported that its
    /// semantic tier degraded (`semantic_degraded`, #345/#603) **and** the answer carries no rows.
    ///
    /// A degraded recall is classified [`Empty`](Self::Empty): it has no rows to show. It is **not**
    /// an empty store — the query never ran against the index — and [`has_data`](Self::has_data)
    /// cannot tell the two apart. Every surface that renders "nothing to show" must therefore ask
    /// this FIRST, or a dead node renders **byte-identically** to a healthy empty store: the #217
    /// "a report that cannot say no" class, which is what #603 is about.
    ///
    /// `None` is the only signal that an empty answer may be believed.
    ///
    /// **The data check is load-bearing, not defensive.** Only a `#345` failure sets
    /// [`query_failed`](RecallEnvelope::query_failed); the lane flag
    /// [`semantic_degraded`](RecallEnvelope::semantic_degraded) is `true` on a fully successful
    /// text-lane recall — `wire.rs`'s `a_hash_node_recalls_through_the_text_lane` asserts exactly
    /// that with `memories[0]` populated. Keying on the lane flag would report a degradation for
    /// every answer a hash-space node ever gives, and a caller that trusted the note over the rows
    /// would throw away records it actually has. When rows are present the note is already carried
    /// by [`render`](Self::render), which appends `filter_note` in every arm, so nothing is lost
    /// by returning `None` here.
    #[must_use]
    pub fn degradation_note(&self) -> Option<&str> {
        let env = self.envelope();
        if !env.query_failed || self.has_data() {
            return None;
        }
        // The wire sets `filter_note` on its degraded arm; a transport that sets only the flag
        // still degrades, so the fallback is a real reason ("a flag with no note"), never `None`.
        Some(
            env.filter_note
                .as_deref()
                .unwrap_or("the node reports its semantic tier is degraded"),
        )
    }

    /// Render the outcome for the model / session context.
    ///
    /// The sentinel line is prepended whenever data exists. `Empty` renders a distinct,
    /// explicit "no memories" line (never an error), so a zero-result recall is legible as
    /// such.
    #[must_use]
    pub fn render(&self) -> String {
        let env = self.envelope();
        match self {
            Self::Records { .. } => {
                let mut out = format!("{MEMORY_SENTINEL}\n");
                let held = env
                    .memories
                    .iter()
                    .filter(|r| r.status != "committed")
                    .count();
                out.push_str(&format!("{} memory record(s):\n", env.memories.len()));
                for r in &env.memories {
                    // #436 S3: a held (non-committed) record is marked so the model can never
                    // mistake a memory awaiting review for durable knowledge.
                    //
                    // #499: the row carries TWO things, and only one of them decides anything.
                    // The sentence is for the model to read; `status_token` is what a gate keys
                    // on. The token goes on EVERY row, committed ones included, because a
                    // held-only marker fails open: a row with no token would be indistinguishable
                    // from a durable one, so dropping the marker would make a held row count as
                    // committed — the false green #499 exists to prevent. With the status carried
                    // positively, "no token" means "unproven", and unproven is never a durable
                    // store. The token is emitted last so the transcript still reads as English.
                    let marker = if r.status == "committed" {
                        format!(" {}", status_token(&r.status))
                    } else {
                        format!(
                            " [{HELD_FOR_REVIEW_PROSE}: {}] {}",
                            r.status,
                            status_token(&r.status)
                        )
                    };
                    out.push_str(&format!(
                        "- [{}] {} ({:.3}, {}){}\n",
                        r.memory_id, r.content, r.confidence, r.domain, marker
                    ));
                }
                if held > 0 {
                    out.push_str(&format!(
                        "{held} of these is/are held for review (not committed knowledge); \
                         accept or reject in the review surface\n"
                    ));
                }
                // #436 S3: the wire appends why a held check failed (or how many were held) here;
                // show it rather than keeping a note the model never reads.
                if let Some(note) = &env.filter_note {
                    out.push_str(note);
                    out.push('\n');
                }
                // #451: an answer served after the reranker was cancelled/absent is RRF-ordered,
                // not reranker-ordered. Say so here, where the turn actually reads the result.
                if let Some(note) = &env.rerank_note {
                    out.push_str(note);
                    out.push('\n');
                }
                out
            }
            Self::Withheld { .. } => {
                let note = env
                    .filter_note
                    .clone()
                    .unwrap_or_else(|| "records were withheld below the confidence floor".into());
                let mut out = format!(
                    "{MEMORY_SENTINEL}\n{} memory record(s); {} withheld below floor {:.2}: {note}\n",
                    env.memories.len(),
                    env.hidden_by_confidence_floor,
                    env.confidence_floor
                );
                if let Some(note) = &env.rerank_note {
                    out.push_str(note);
                    out.push('\n');
                }
                out
            }
            Self::Empty { .. } => {
                // #603: a DEGRADED empty result (the query never ran) must not be worded as a
                // healthy empty store. The classification is `Empty` either way, so the wording —
                // not the variant — is what carries the distinction to the reader.
                //
                // The predicate is `query_failed`, NOT `semantic_degraded`: the latter is true on
                // a healthy hash-lane recall, so keying on it made every empty answer from a node
                // without a semantic embedder claim its result meant nothing (#603).
                // Arm 4 of `scripts/bundle-session-smoke.sh` accepts ONLY a record sentinel or this
                // exact phrase; an answer carrying neither reads as "the tool said nothing", a
                // different failure from "the store holds no such record". So the phrase must
                // appear in BOTH arms. What must not appear in the degraded arm is the CLAIM it
                // normally carries (the #217 defect this variant exists to prevent), so the
                // degraded branch qualifies it in place rather than dropping the phrase.
                let mut out = if env.query_failed {
                    format!(
                        "SAGE: no memories matched this query (the node returned 0 and withheld 0 \
                         — but the semantic tier did not answer, so this says NOTHING about what \
                         the store holds)\nSAGE: recall DEGRADED — {}\n",
                        self.degradation_note().unwrap_or("")
                    )
                } else {
                    "SAGE: no memories matched this query (the node returned 0 and withheld 0 — the store has no such record)\n"
                        .to_string()
                };
                // #498: a zero-result committed recall says nothing about rows the gate is
                // holding. The queue count (or its read failure) is on the envelope, and it must
                // be read here — otherwise a held row is invisible exactly when nothing ranked.
                // On the degraded arm `filter_note` IS the reason already emitted above, so it is
                // not repeated; only a healthy answer's holding note reaches this point.
                let holding = if env.query_failed {
                    None
                } else {
                    env.filter_note.as_deref()
                };
                if let Some(note) = holding {
                    out.push_str(note);
                    out.push('\n');
                }
                if let Some(note) = &env.rerank_note {
                    out.push_str(note);
                    out.push('\n');
                }
                out
            }
        }
    }
}

/// The **staged** result of `sage_remember` (spec §3.2; fixture `remember-fact.json`).
///
/// This is the authoritative client-side result. The committed-remember response is **OPEN**
/// (§3.2) and is deliberately not modeled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StagedRecord {
    /// Always `true` in the observed staging shape.
    pub staged: bool,
    /// Grounding status (`none`|…). `none` = stored without corroboration, ranks lower.
    pub grounding: String,
    /// The model-facing note.
    pub note: String,
    /// Whether the node has already stored the record. Absent in the offline/observed staging
    /// capture (nothing was committed there); present and `false` on the live staging path, so
    /// the model can tell "staged, not yet stored" from "stored" (#322).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<bool>,
}

impl StagedRecord {
    /// The observed model-facing staging text for an **ungrounded** fact (spec §2/§3.2).
    pub const UNGROUNDED_NOTE: &str = "Staged (grounding: none). It is committed at the end of this turn if the turn verifies, and dropped if it does not. Its specifics were not found in anything this turn actually read or ran, so it will be stored WITHOUT corroboration: recallable, but it will not outrank checked knowledge. Establish it from a real source (read the file, run the check) and it will rank.";

    /// The live staging text (#322): the observed note, plus the one fact the capture could not
    /// state — the record is **not stored yet**. It is written only at the verified end of the
    /// turn, and a later recall is how the model confirms it persisted.
    ///
    /// #488: a later recall is **not** an unconditional confirmation. The recall returns ranked
    /// top-k rows, and a write the node still reports `proposed` appears only from the held lane
    /// (status `proposed`) and only when it ranks; the note says so, so a missing record is not
    /// misread as a loss. The read-back is time-scoped: the node's auto-voter can commit it
    /// moments later (job 177498 at sha 03556093: held at read-back, committed 0.086 s later).
    pub const NOT_YET_STORED_NOTE: &str = "Staged, NOT YET STORED (grounding: none). It is written to SAGE only at the verified end of this turn, and dropped if the turn does not verify. Its specifics were not found in anything this turn actually read or ran, so it will be stored WITHOUT corroboration: recallable, but it will not outrank checked knowledge. Recall it in a later turn to confirm it persisted — but a write the node still reports as `proposed` appears only from the held lane and only when it ranks among the top-K proposed rows, so absence is not proof it was lost.";

    /// Build the observed `{staged:true, grounding:"none", note}` shape.
    #[must_use]
    pub fn ungrounded() -> Self {
        Self {
            staged: true,
            grounding: "none".into(),
            note: Self::UNGROUNDED_NOTE.into(),
            stored: None,
        }
    }

    /// Build the live staging shape: staged, explicitly **not stored yet** (#322).
    #[must_use]
    pub fn not_yet_stored() -> Self {
        Self {
            staged: true,
            grounding: "none".into(),
            note: Self::NOT_YET_STORED_NOTE.into(),
            stored: Some(false),
        }
    }
}

/// The `sage_backlog` response: the open tasks. The spec observed it returns **only tasks
/// assigned to the calling agent id** (§5); the per-task shape is **OPEN**, so tasks are held
/// as raw [`Value`].
pub type BacklogResponse = Vec<Value>;

#[cfg(test)]
mod tests {
    use super::*;

    fn record(status: &str) -> MemoryRecord {
        MemoryRecord {
            memory_id: "mem-1".into(),
            content: "a fact the gate held".into(),
            confidence: 0.8,
            memory_type: "fact".into(),
            domain: "home.facts".into(),
            status: status.into(),
            created_at: "2026-11-01T00:00:00Z".into(),
            content_hash: "hash".into(),
            submitting_agent: "agent".into(),
            corroboration_count: 0,
            challenge_count: 0,
            source_kind: "local_native".into(),
            foreign: false,
            classification: 0,
            trust: String::new(),
            evidence_counts_available: false,
        }
    }

    fn envelope(record: MemoryRecord) -> RecallEnvelope {
        RecallEnvelope {
            memories: vec![record],
            total_count: 1,
            confidence_floor: 0.7,
            hidden_by_confidence_floor: 0,
            filter_note: None,
            recall_mode: "semantic_only".into(),
            semantic_degraded: false,
            query_failed: false,
            rerank_note: None,
        }
    }

    /// #436 S3: a held (proposed) fact is VISIBLE in the rendered recall and marked, so it can
    /// never read as committed knowledge — and never silently vanish.
    ///
    /// #499: the row now carries BOTH halves — the sentence for the model and the token for a
    /// gate. Both are asserted here so neither can be dropped by accident.
    #[test]
    fn a_proposed_record_renders_as_held() {
        let text = RecallOutcome::from_envelope(envelope(record("proposed"))).render();
        assert!(text.contains("a fact the gate held"), "{text}");
        assert!(text.contains("HELD FOR REVIEW: proposed"), "{text}");
        assert!(text.contains("held for review"), "{text}");
        assert!(
            text.contains(&status_token("proposed")),
            "the stable token is missing: {text}"
        );
    }

    /// #499: the token is a WIRE CONTRACT, pinned as a literal. A gate keys on these exact bytes,
    /// so changing them is a silent breakage rather than a visible one — this test makes it a
    /// visible one. The prose is deliberately NOT pinned the same way: it may be reworded freely.
    #[test]
    fn the_held_marker_is_a_pinned_wire_token() {
        assert_eq!(status_token("committed"), "[[SAGE:STATUS:committed]]");
        assert_eq!(status_token("proposed"), "[[SAGE:STATUS:proposed]]");
        // Distinct from the data sentinel: "the node has data" is a different question from "what
        // is this row's status", and they must not share a token.
        assert_ne!(status_token("proposed"), MEMORY_SENTINEL);
    }

    /// #499: **every** row carries its status, and exactly one token per row — so a gate classifies
    /// by reading a token rather than by trusting a sentence, and a row with no token at all is
    /// unproven rather than silently counted as committed.
    #[test]
    fn every_row_carries_exactly_one_status_token() {
        let mut env = envelope(record("proposed"));
        env.memories.push(record("committed"));
        env.total_count = 2;
        let text = RecallOutcome::from_envelope(env).render();
        let rows: Vec<&str> = text.lines().filter(|l| l.starts_with("- [")).collect();
        assert_eq!(rows.len(), 2, "{text}");
        for row in &rows {
            assert_eq!(
                row.matches("[[SAGE:STATUS:").count(),
                1,
                "every row carries exactly one status token: {row}"
            );
        }
        assert_eq!(
            text.matches(&status_token("proposed")).count(),
            1,
            "the held row is marked held: {text}"
        );
        assert_eq!(
            text.matches(&status_token("committed")).count(),
            1,
            "the committed row is marked committed: {text}"
        );
    }

    /// The prose still marks a held row for the model, and a committed row is still not labelled as
    /// awaiting a decision — the #436 S3 guarantee is unchanged by #499.
    #[test]
    fn a_committed_record_is_not_marked_held() {
        let text = RecallOutcome::from_envelope(envelope(record("committed"))).render();
        assert!(text.contains("a fact the gate held"), "{text}");
        assert!(!text.contains("HELD FOR REVIEW"), "{text}");
        assert!(!text.contains("held for review"), "{text}");
        // The token is present — that is how it reads as committed — but never the held one.
        assert!(text.contains(&status_token("committed")), "{text}");
        assert!(!text.contains(&status_token("proposed")), "{text}");
    }

    /// #498: a zero-result committed recall must still carry the held-queue count. The window in
    /// which a held row ranks can be empty; the held rows are not. `Empty` therefore renders the
    /// envelope's note, so "no memories matched" never reads as "nothing is held".
    #[test]
    fn an_empty_recall_still_renders_the_held_queue_note() {
        let envelope = RecallEnvelope {
            memories: Vec::new(),
            total_count: 0,
            confidence_floor: 0.7,
            hidden_by_confidence_floor: 0,
            filter_note: Some("2 held rows exist, see /review-queue".into()),
            recall_mode: "semantic_only".into(),
            semantic_degraded: false,
            query_failed: false,
            rerank_note: None,
        };
        let text = RecallOutcome::from_envelope(envelope).render();
        assert!(text.contains("no memories matched this query"), "{text}");
        assert!(
            text.contains("2 held rows exist, see /review-queue"),
            "{text}"
        );
    }

    /// #451: an RRF fallback must be READ in the rendered result, not only in `--debug`. The
    /// note is appended to every non-empty variant (and Empty) so the turn cannot present
    /// reranker-less ordering without saying so.
    #[test]
    fn a_rerank_fallback_note_is_rendered_in_the_turn_output() {
        let mut outcome = RecallOutcome::from_envelope(envelope(record("committed")));
        assert!(!outcome.render().contains("RERANK FALLBACK"));
        outcome.envelope_mut().rerank_note = Some("RERANK FALLBACK: test note".into());
        let text = outcome.render();
        assert!(text.contains("RERANK FALLBACK: test note"), "{text}");
    }
}
