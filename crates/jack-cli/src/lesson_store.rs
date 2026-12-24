//! #397: SAGE-backed [`LessonStorage`].
//!
//! Issue #369 left lessons living only in `~/.jack/lessons/*.lessons.jsonl` under positional
//! labels (`l0`, `l3`), so an outcome report had no SAGE memory id to name and outcome ranking
//! could never act. Spec `docs/spec/dynmem/reasoning-agent.md` §6.2 already fixes the namespace:
//! lessons are stored in SAGE under `jack-lessons/<project>/<role>/<domain>`, deliberately
//! **outside** the memory gate's facts domain (`LessonScope::lesson_domain`).
//!
//! This module is the node-backed half. It lives in `jack-cli` (not `jack-core`) because
//! `jack-core` has no `jack-sage` dependency and `jack-sage` has no `jack-core` dependency, so
//! the crate that already depends on both is the one where the two traits meet.
//!
//! ## How a generation maps onto the node
//!
//! Every record is one SAGE memory in the scope's own `jack-lessons/...` domain, whose content is
//! the record's own JSON:
//!
//! * one **lesson** memory per lesson (`{"record":"lesson", ...}`), the write returning the
//!   node's `memory_id`; that id replaces the positional `Lesson::id`, so the id a match carries
//!   into the outcome report (`outcome_wiring::resolution_from_record`) is the node's real id;
//! * one **generation** memory holding the whole set with those real ids (`Generation::to_value`);
//! * one **pointer** memory (the single commit point, §6.3);
//! * last-write-wins **trial** and **status** memories, folded in storage order on read-back,
//!   exactly as the file store folds its own last-line-wins records.
//!
//! ## Offline fallback
//!
//! The node is authoritative; a [`LessonFileStore`] beside it is the offline fallback and mirror.
//! [`open_lesson_store`] returns the file store alone when there is no live node (including the
//! memory-off switch), so the no-node path is byte-identical to before. The reasoning gate is
//! passed in as `gate_on`: when it is false the node store is NOT built and the one-time migration
//! is NOT attempted, so the "no store call when the gate is off" contract holds by construction —
//! the window's store is the same file store it always had, and a gate-off session performs no
//! node reads or uploads.
//!
//! ## One-time migration
//!
//! `NodeLessonStore::migrate_from_file` runs once per scope at session start. It is skipped when
//! the node already has a pointer (idempotent), and a partial failure leaves generation memories
//! written but inert (no pointer yet) so the next session resumes from the missing numbers.

// The node half's only production caller is the `live-transport`-gated driver (`turn::prepare`),
// so without the feature the module compiles with no production user; its tests still exercise it.
#![cfg_attr(not(feature = "live-transport"), allow(dead_code))]

#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::reasoning::{
    Generation, GenerationStatus, Lesson, LessonFileStore, LessonPointer, LessonScope,
    LessonStorage, PairedOutcome, StoreError, Trial,
};
use serde_json::{json, Value};

/// The node seam the store writes through.
///
/// It is a trait so the store's rules are testable over an in-memory double, and so the wire
/// adapter is one small implementation in `sage.rs` rather than protocol code inside the store.
/// A transport failure is [`StoreError::Io`]: that is what makes "no node, fall back to the file
/// store" distinguishable from "the node answered a malformed record".
pub trait LessonNode: Send + Sync {
    /// Write one memory in `domain` and return the node's `memory_id`.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the node is unreachable or refuses the write.
    fn write_memory(&self, domain: &str, content: &str) -> Result<String, StoreError>;

    /// Every memory in `domain`, in storage order, as `(memory_id, content)`.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the node is unreachable or refuses the read.
    fn list_memories(&self, domain: &str) -> Result<Vec<(String, String)>, StoreError>;
}

/// The lesson record as one node memory payload: the existing `lessons.jsonl` lesson shape plus
/// the `record` tag so one domain can hold lessons and generations without ambiguity.
///
/// #428: `gen` and `position` name the lesson's place in its generation so a resumed migration can
/// recognise the lesson rows an earlier, failed attempt already wrote instead of uploading them
/// again.
fn lesson_to_value(lesson: &Lesson, gen: u64, position: usize) -> Value {
    json!({
        "record": "lesson",
        "gen": gen,
        "position": position,
        "id": lesson.id,
        "when": lesson.cue,
        "lesson": lesson.instruction,
        "prefer": lesson.prefer,
        "avoid": lesson.avoid,
        "stored_rank": lesson.stored_rank,
    })
}

/// The node-backed store: node first, [`LessonFileStore`] as the offline fallback and mirror.
pub struct NodeLessonStore {
    node: Arc<dyn LessonNode>,
    fallback: Arc<LessonFileStore>,
    /// Serialises `append_generation` within this process: the node has no compare-and-set append,
    /// so the `max + 1` read and the write are kept under one lock here.
    write_lock: Mutex<()>,
}

impl NodeLessonStore {
    /// Wrap a node and the file store that mirrors it.
    #[must_use]
    pub fn new(node: Arc<dyn LessonNode>, fallback: Arc<LessonFileStore>) -> Self {
        Self {
            node,
            fallback,
            write_lock: Mutex::new(()),
        }
    }

    /// Every row in `scope`'s node domain, parsed, paired with the node's `memory_id`.
    fn rows_with_ids(&self, scope: &LessonScope) -> Result<Vec<(String, Value)>, StoreError> {
        let rows = self.node.list_memories(&scope.lesson_domain())?;
        let mut values = Vec::with_capacity(rows.len());
        for (memory_id, content) in rows {
            let value: Value = serde_json::from_str(&content).map_err(|err| {
                StoreError::Malformed(format!("a lesson memory is not JSON: {err}"))
            })?;
            values.push((memory_id, value));
        }
        Ok(values)
    }

    /// Every record in `scope`'s node domain, parsed.
    fn rows(&self, scope: &LessonScope) -> Result<Vec<Value>, StoreError> {
        Ok(self
            .rows_with_ids(scope)?
            .into_iter()
            .map(|(_memory_id, value)| value)
            .collect())
    }

    /// The generations among `rows`, in number order.
    fn generations_in(rows: &[Value]) -> Result<Vec<Generation>, StoreError> {
        let mut generations: Vec<Generation> = Vec::new();
        for value in rows {
            if value.get("record").and_then(Value::as_str) == Some("generation") {
                generations.push(Generation::from_value(value)?);
            }
        }
        generations.sort_by_key(|generation| generation.gen);
        Ok(generations)
    }

    /// The last pointer among `rows`, if any.
    fn pointer_in(rows: &[Value]) -> Result<Option<LessonPointer>, StoreError> {
        let mut pointer = None;
        for value in rows {
            if value.get("record").and_then(Value::as_str) == Some("pointer") {
                pointer = Some(LessonPointer::from_value(value)?);
            }
        }
        Ok(pointer)
    }

    /// The generations stored on the node, in number order.
    fn node_generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
        Self::generations_in(&self.rows(scope)?)
    }

    /// The last pointer written on the node, if any.
    fn node_pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
        Self::pointer_in(&self.rows(scope)?)
    }

    /// Whether `value` is the node row an earlier attempt wrote for lesson `position` of `gen`.
    ///
    /// #428: a resumed migration looks for its own already-written lesson rows by the
    /// `(gen, position)` pair it stamped on them, and additionally requires the identity fields the
    /// payload carries to agree — so a hand-edited or foreign row cannot make the store adopt a
    /// lesson it did not write. The wire adapter's per-write `write_nonce` field is ignored on
    /// purpose: it is that write's own audit marker, not part of the lesson.
    fn is_own_lesson_row(value: &Value, gen: u64, position: usize, lesson: &Lesson) -> bool {
        if value.get("record").and_then(Value::as_str) != Some("lesson") {
            return false;
        }
        value.get("gen").and_then(Value::as_u64) == Some(gen)
            && value.get("position").and_then(Value::as_u64) == u64::try_from(position).ok()
            && value.get("when").and_then(Value::as_str) == Some(lesson.cue.as_str())
            && value.get("lesson").and_then(Value::as_str) == Some(lesson.instruction.as_str())
    }

    /// Fold the last-wins `trial` records for `generation` out of `rows`, or an all-zero trial.
    fn trial_in(rows: &[Value], generation: u64) -> Trial {
        let mut trial = Trial::default();
        for value in rows {
            if value.get("record").and_then(Value::as_str) == Some("trial")
                && value.get("gen").and_then(Value::as_u64) == Some(generation)
            {
                trial = Trial::from_value(value);
            }
        }
        trial
    }

    /// Fold the last-wins `status` and `paired` records for `generation` out of `rows`.
    fn status_in(
        rows: &[Value],
        generation: u64,
    ) -> Result<(GenerationStatus, Option<PairedOutcome>), StoreError> {
        let mut status = GenerationStatus::Candidate;
        let mut paired = None;
        for value in rows {
            if value.get("record").and_then(Value::as_str) == Some("status")
                && value.get("gen").and_then(Value::as_u64) == Some(generation)
            {
                let word = value
                    .get("status")
                    .and_then(Value::as_str)
                    .ok_or_else(|| StoreError::Malformed("a status needs a status word".into()))?;
                status = GenerationStatus::from_stored(word)?;
                paired = match value.get("paired") {
                    Some(paired) if !paired.is_null() => Some(PairedOutcome::from_value(paired)?),
                    _ => None,
                };
            }
        }
        Ok((status, paired))
    }

    /// The folded trial for `generation` (last write wins), or an all-zero trial.
    fn node_trial(&self, scope: &LessonScope, generation: u64) -> Result<Trial, StoreError> {
        Ok(Self::trial_in(&self.rows(scope)?, generation))
    }

    /// The folded status and paired outcome for `generation` (last write wins).
    fn node_status(
        &self,
        scope: &LessonScope,
        generation: u64,
    ) -> Result<(GenerationStatus, Option<PairedOutcome>), StoreError> {
        Self::status_in(&self.rows(scope)?, generation)
    }

    /// Write each lesson as its own node memory, take the node's real `memory_id` as the lesson's
    /// id, then write the whole generation record carrying those ids. Returns the stored
    /// generation so the caller and the file mirror both see the id-bearing record.
    ///
    /// #428: a lesson row an earlier attempt already wrote is adopted with its existing
    /// `memory_id` instead of being uploaded again — the only completion witness is the generation
    /// record, so a failure between the lesson rows and the record leaves the rows behind, and
    /// re-uploading them would accumulate a second copy of every lesson in the domain (and count
    /// against the node's non-paginated `GET /v1/memory/list` cap).
    fn write_generation_to_node(
        &self,
        scope: &LessonScope,
        generation: &Generation,
    ) -> Result<Generation, StoreError> {
        let domain = scope.lesson_domain();
        let existing = self.rows_with_ids(scope)?;
        let mut lessons = Vec::with_capacity(generation.lessons.len());
        for (position, lesson) in generation.lessons.iter().enumerate() {
            let memory_id = match existing.iter().find(|(_id, value)| {
                Self::is_own_lesson_row(value, generation.gen, position, lesson)
            }) {
                Some((id, _value)) => id.clone(),
                None => self.node.write_memory(
                    &domain,
                    &lesson_to_value(lesson, generation.gen, position).to_string(),
                )?,
            };
            let mut stored = lesson.clone();
            stored.id = memory_id;
            lessons.push(stored);
        }
        let stored = Generation {
            gen: generation.gen,
            lessons,
            from_failure: generation.from_failure.clone(),
            trial: generation.trial,
        };
        self.node
            .write_memory(&domain, &stored.to_value().to_string())?;
        Ok(stored)
    }

    /// Carry `generation`'s trial and status from the file store to the node, when the node does
    /// not already hold them.
    ///
    /// #428: returns whether anything was written. A generation whose record committed while its
    /// carry failed reads as `committed` on the next run, so this repair — reached for committed
    /// generations too — is what retries the carry; without it the score silently degrades to the
    /// all-zero `Trial` / `GenerationStatus::Candidate` on read-back. A value the node already
    /// holds is never overwritten: the node is authoritative once it has a score of its own.
    ///
    /// `node_rows` is the node domain as the caller read it, so the repair sweep pays one list
    /// read rather than one per generation.
    fn carry_score_if_missing(
        &self,
        scope: &LessonScope,
        generation: &Generation,
        node_rows: &[Value],
    ) -> Result<bool, StoreError> {
        let mut wrote = false;
        let trial = self.fallback.trial_of(scope, generation.gen)?;
        if trial != Trial::default()
            && Self::trial_in(node_rows, generation.gen) == Trial::default()
        {
            self.put_trial(scope, generation.gen, trial)?;
            wrote = true;
        }
        let status = self.fallback.status_of(scope, generation.gen)?;
        let paired = self.fallback.paired_of(scope, generation.gen)?;
        let (node_status, node_paired) = Self::status_in(node_rows, generation.gen)?;
        let has_carry = status != GenerationStatus::Candidate || paired.is_some();
        let node_is_empty = node_status == GenerationStatus::Candidate && node_paired.is_none();
        if has_carry && node_is_empty {
            self.put_status(scope, generation.gen, status, paired)?;
            wrote = true;
        }
        Ok(wrote)
    }

    /// Write a record memory, mirroring it into the file store best-effort (the node is
    /// authoritative; the mirror only serves offline reads).
    fn write_record(&self, scope: &LessonScope, record: &Value) -> Result<(), StoreError> {
        self.node
            .write_memory(&scope.lesson_domain(), &record.to_string())?;
        Ok(())
    }

    /// Copy every generation (and its trial/status) and then the pointer from the file store to
    /// the node, once.
    ///
    /// Idempotent: skipped entirely when the node already names a pointer and holds every local
    /// generation; skipped per generation number otherwise. A failure part-way still publishes a
    /// pointer naming the generations that committed (§6.3 A.8), written to the node only so the
    /// file pointer the next run resumes towards is left intact.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] if the node or the file store could not be read or written; a malformed
    /// record is returned as such.
    pub fn migrate_from_file(&self, scope: &LessonScope) -> Result<usize, StoreError> {
        let Some(pointer) = self.fallback.pointer(scope)? else {
            return Ok(0);
        };
        let file_generations = self.fallback.generations(scope)?;
        // One domain read serves the committed/pending split AND the #428 carry repair below, so a
        // resumed start pays no extra list request.
        let node_rows = self.rows(scope)?;
        let node_generations = Self::generations_in(&node_rows)?;
        // #397: the migration is complete only when the node names a pointer AND holds every
        // local generation. A partial pointer published after a failed generation therefore still
        // resumes on the next run instead of latching the lane on the partial set for good.
        let mut committed: Vec<u64> = Vec::new();
        let mut pending: Vec<&Generation> = Vec::new();
        for generation in &file_generations {
            if node_generations
                .iter()
                .any(|stored| stored.gen == generation.gen)
            {
                committed.push(generation.gen);
            } else {
                pending.push(generation);
            }
        }
        let mut migrated = 0usize;
        let mut failed: Option<StoreError> = None;
        // #428: a generation whose record committed on an earlier run while its trial/status carry
        // failed reads as `committed` here, so the committed/pending split alone would never
        // revisit it. Retry the missing carry for every committed generation — inside the same
        // failure accounting as a pending upload, so a refused repair is reported and the partial
        // pointer below still names what committed. The one `node_rows` read above serves the
        // sweep; every write is keyed by generation number, so a record written for one generation
        // can never mask another's.
        for generation in &file_generations {
            if !committed.contains(&generation.gen) {
                continue;
            }
            match self.carry_score_if_missing(scope, generation, &node_rows) {
                Ok(true) => migrated += 1,
                Ok(false) => {}
                Err(err) => {
                    failed = Some(err);
                    break;
                }
            }
        }
        if failed.is_none() && pending.is_empty() && self.node_pointer(scope)?.is_some() {
            return Ok(migrated);
        }
        if failed.is_none() {
            for generation in pending {
                let carried = (|| -> Result<(), StoreError> {
                    self.write_generation_to_node(scope, generation)?;
                    // Trials and statuses are carried too, so a migrated generation keeps its
                    // score.
                    let rows = self.rows(scope)?;
                    self.carry_score_if_missing(scope, generation, &rows)?;
                    Ok(())
                })();
                match carried {
                    Ok(()) => {
                        committed.push(generation.gen);
                        migrated += 1;
                    }
                    // #397: a node answer that is not a refusal must not abort the whole migration
                    // and leave every lane on `no-live-lessons`. The generations already written
                    // are inert on their own (§6.3 A.8), so the pointer below publishes what
                    // committed.
                    Err(err) => {
                        failed = Some(err);
                        break;
                    }
                }
            }
        }
        if let Some(err) = failed {
            // #397: publish what committed even when a later generation did not. The pointer may
            // only name a generation the node holds, so when the file pointer's live generation
            // did not migrate the highest committed one is published instead: a lane with some
            // lessons beats `no-live-lessons` on every lane.
            if !committed.is_empty() {
                let gen = committed.iter().max().copied().unwrap_or(pointer.live);
                let publish = LessonPointer {
                    scope: scope.clone(),
                    live: gen,
                    best: gen,
                };
                // Node only: mirroring this into the file store would overwrite the pointer the
                // next run resumes towards.
                self.write_record(scope, &publish.to_value())?;
            }
            return Err(err);
        }
        self.put_pointer(&pointer)?;
        Ok(migrated)
    }
}

impl LessonStorage for NodeLessonStore {
    fn generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
        match self.node_generations(scope) {
            Ok(generations) => Ok(generations),
            Err(StoreError::Io(_)) => self.fallback.generations(scope),
            Err(err) => Err(err),
        }
    }

    fn pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
        match self.node_pointer(scope) {
            Ok(pointer) => Ok(pointer),
            Err(StoreError::Io(_)) => self.fallback.pointer(scope),
            Err(err) => Err(err),
        }
    }

    /// #880 H1: without this the cold-start borrow never fired in a live session.
    ///
    /// The trait default is `Ok(vec![])` — "this store cannot enumerate" — and it is the default
    /// this store inherited, so `borrowed_lessons` saw no candidates and a live first attempt stayed
    /// bare however many lessons other projects held. The file store overrides it; a session with a
    /// SAGE node is handed THIS store instead and silently lost the feature entirely.
    ///
    /// Mirror only, because the wire has no listing route: `LessonNode` exposes `write_memory` and
    /// `list_memories(domain)` and nothing that names the domains that exist, so the only index of
    /// which `jack-lessons/...` domains exist is the local mirror, which every node write maintains
    /// best-effort for exactly this offline read. Unlike `generations` and `pointer` it does not ask
    /// the node first — it cannot, and so it also cannot fail because of the node.
    ///
    /// The limit that follows: `put_generation` swallows its mirror write (`let _ = …`), so a scope
    /// whose mirror write failed sits on the node and is never offered here, and a scope written on
    /// another machine stays invisible until this one writes or migrates it. A short candidate list
    /// still beats no candidate list.
    fn scopes(&self) -> Result<Vec<LessonScope>, StoreError> {
        self.fallback.scopes()
    }

    fn put_generation(
        &self,
        scope: &LessonScope,
        generation: &Generation,
    ) -> Result<(), StoreError> {
        let existing = match self.node_generations(scope) {
            Err(StoreError::Io(_)) => return self.fallback.put_generation(scope, generation),
            other => other?,
        };
        if existing.iter().any(|stored| stored.gen == generation.gen) {
            return Err(StoreError::NumberTaken {
                scope: scope.lesson_domain(),
                gen: generation.gen,
            });
        }
        let stored = self.write_generation_to_node(scope, generation)?;
        // Best effort: the node is authoritative and the mirror only serves offline reads — and a
        // migrated generation already exists in the file it came from.
        let _ = self.fallback.put_generation(scope, &stored);
        Ok(())
    }

    fn put_pointer(&self, pointer: &LessonPointer) -> Result<(), StoreError> {
        let scope = &pointer.scope;
        let generations = match self.node_generations(scope) {
            Err(StoreError::Io(_)) => return self.fallback.put_pointer(pointer),
            other => other?,
        };
        if !generations.iter().any(|stored| stored.gen == pointer.live) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen: pointer.live,
            });
        }
        if !generations.iter().any(|stored| stored.gen == pointer.best) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen: pointer.best,
            });
        }
        self.write_record(scope, &pointer.to_value())?;
        let _ = self.fallback.put_pointer(pointer);
        Ok(())
    }

    fn commit_pointer(
        &self,
        pointer: &LessonPointer,
        expected_live: Option<u64>,
    ) -> Result<(), StoreError> {
        let scope = &pointer.scope;
        let current = match self.node_pointer(scope) {
            Err(StoreError::Io(_)) => {
                return self.fallback.commit_pointer(pointer, expected_live);
            }
            other => other?,
        };
        let found = current.as_ref().map(|pointer| pointer.live);
        if found != expected_live {
            return Err(StoreError::Stale {
                scope: scope.lesson_domain(),
                expected: expected_live,
                found,
            });
        }
        self.put_pointer(pointer)
    }

    fn append_generation(
        &self,
        scope: &LessonScope,
        lessons: Vec<Lesson>,
        from_failure: Option<String>,
        cap: usize,
    ) -> Result<Generation, StoreError> {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing = match self.node_generations(scope) {
            Err(StoreError::Io(_)) => {
                return self
                    .fallback
                    .append_generation(scope, lessons, from_failure, cap);
            }
            other => other?,
        };
        let next = existing.iter().map(|stored| stored.gen).max().unwrap_or(0) + 1;
        let generation = Generation::new(next, lessons, from_failure, cap)?;
        let stored = self.write_generation_to_node(scope, &generation)?;
        let _ = self.fallback.put_generation(scope, &stored);
        Ok(stored)
    }

    fn trial_of(&self, scope: &LessonScope, gen: u64) -> Result<Trial, StoreError> {
        match self.node_trial(scope, gen) {
            Ok(trial) => Ok(trial),
            Err(StoreError::Io(_)) => self.fallback.trial_of(scope, gen),
            Err(err) => Err(err),
        }
    }

    fn put_trial(&self, scope: &LessonScope, gen: u64, trial: Trial) -> Result<(), StoreError> {
        let existing = match self.node_generations(scope) {
            Err(StoreError::Io(_)) => return self.fallback.put_trial(scope, gen, trial),
            other => other?,
        };
        if !existing.iter().any(|stored| stored.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        let record = json!({
            "record": "trial",
            "gen": gen,
            "successes": trial.successes,
            "tasks": trial.tasks,
            "matched_tasks": trial.matched_tasks,
        });
        self.write_record(scope, &record)?;
        let _ = self.fallback.put_trial(scope, gen, trial);
        Ok(())
    }

    fn bump_trial(
        &self,
        scope: &LessonScope,
        gen: u64,
        successes: u64,
        tasks: u64,
        matched_tasks: u64,
    ) -> Result<Trial, StoreError> {
        let existing = match self.node_generations(scope) {
            Err(StoreError::Io(_)) => {
                return self
                    .fallback
                    .bump_trial(scope, gen, successes, tasks, matched_tasks);
            }
            other => other?,
        };
        if !existing.iter().any(|stored| stored.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        let current = self.node_trial(scope, gen)?;
        let next = Trial {
            successes: current.successes.saturating_add(successes),
            tasks: current.tasks.saturating_add(tasks),
            matched_tasks: current.matched_tasks.saturating_add(matched_tasks),
        };
        self.write_record(
            scope,
            &json!({
                "record": "trial",
                "gen": gen,
                "successes": next.successes,
                "tasks": next.tasks,
                "matched_tasks": next.matched_tasks,
            }),
        )?;
        let _ = self.fallback.put_trial(scope, gen, next);
        Ok(next)
    }

    fn status_of(&self, scope: &LessonScope, gen: u64) -> Result<GenerationStatus, StoreError> {
        match self.node_status(scope, gen) {
            Ok((status, _)) => Ok(status),
            Err(StoreError::Io(_)) => self.fallback.status_of(scope, gen),
            Err(err) => Err(err),
        }
    }

    fn paired_of(
        &self,
        scope: &LessonScope,
        gen: u64,
    ) -> Result<Option<PairedOutcome>, StoreError> {
        match self.node_status(scope, gen) {
            Ok((_, paired)) => Ok(paired),
            Err(StoreError::Io(_)) => self.fallback.paired_of(scope, gen),
            Err(err) => Err(err),
        }
    }

    fn put_status(
        &self,
        scope: &LessonScope,
        gen: u64,
        status: GenerationStatus,
        paired: Option<PairedOutcome>,
    ) -> Result<(), StoreError> {
        let existing = match self.node_generations(scope) {
            Err(StoreError::Io(_)) => {
                return self.fallback.put_status(scope, gen, status, paired);
            }
            other => other?,
        };
        if !existing.iter().any(|stored| stored.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        let record = json!({
            "record": "status",
            "gen": gen,
            "status": status.as_str(),
            "paired": paired.map(PairedOutcome::to_value),
        });
        self.write_record(scope, &record)?;
        let _ = self.fallback.put_status(scope, gen, status, paired);
        Ok(())
    }
}

/// #397: the live-node [`LessonNode`] adapter — the SAGE wire's domain-memory routes.
///
/// TODO(#397): the read route is `GET /v1/memory/list` (spec sage-client.md §7); the lesson
/// domain is read whole and folded in storage order by [`NodeLessonStore`], so one read of the
/// domain is what the adapter asks for.
#[cfg(feature = "live-transport")]
pub(crate) struct SageLessonNode {
    surface: crate::sage::SageSurface,
}

#[cfg(feature = "live-transport")]
impl LessonNode for SageLessonNode {
    fn write_memory(&self, domain: &str, content: &str) -> Result<String, StoreError> {
        match self.surface.write_domain_memory(domain, content) {
            Some(Ok(id)) => Ok(id),
            Some(Err(err)) => Err(StoreError::Io(err.to_string())),
            None => Err(StoreError::Io("this session has no live SAGE node".into())),
        }
    }

    fn list_memories(&self, domain: &str) -> Result<Vec<(String, String)>, StoreError> {
        match self.surface.list_domain_memories(domain) {
            Some(Ok(rows)) => Ok(rows),
            Some(Err(err)) => Err(StoreError::Io(err.to_string())),
            None => Err(StoreError::Io("this session has no live SAGE node".into())),
        }
    }
}

/// #397: the node adapter for a session surface — `None` when the surface has no live wire, so
/// the caller falls back to the file store exactly as it did before.
#[cfg(feature = "live-transport")]
#[must_use]
pub(crate) fn lesson_node_for(surface: &crate::sage::SageSurface) -> Option<Arc<dyn LessonNode>> {
    surface.is_live().then(|| {
        Arc::new(SageLessonNode {
            surface: surface.clone(),
        }) as Arc<dyn LessonNode>
    })
}

/// #397: without the live transport feature there is no wire to adapt, so the caller keeps the
/// file store.
#[cfg(not(feature = "live-transport"))]
#[must_use]
pub(crate) fn lesson_node_for(_surface: &crate::sage::SageSurface) -> Option<Arc<dyn LessonNode>> {
    None
}

/// #397: the `-p` driver's node adapter: the session's own surface when it has a live wire.
#[must_use]
pub(crate) fn live_session_lesson_node() -> Option<Arc<dyn LessonNode>> {
    #[cfg(feature = "live-transport")]
    {
        lesson_node_for(&crate::sage::session_surface())
    }
    #[cfg(not(feature = "live-transport"))]
    {
        None
    }
}

#[must_use]
pub(crate) fn open_lesson_store(
    dir: std::path::PathBuf,
    node: Option<Arc<dyn LessonNode>>,
    scope: &LessonScope,
    gate_on: bool,
) -> Arc<dyn LessonStorage> {
    // #428: this function IS the body of the `reasoning-window-store` startup step, and on a
    // resumed session that step ran well past the drift rebuild it also spans — leaving everything
    // after the rebuild unattributed in the `--debug` log. The `jack-startup-step` lines below split
    // it into the parts that actually run here — the file-store open, the node-store construction,
    // and the one-time `migrate_from_file` (both its completion and its refusal) — so a rolled
    // lane's log names the slow sub-step instead of showing a silent gap. Trace only: no order, no
    // value and no behaviour changes.
    let file_step = std::time::Instant::now();
    crate::startup_overlap::log_step("reasoning-window-store-file-open", "start", None);
    let fallback = Arc::new(LessonFileStore::open(dir));
    crate::startup_overlap::log_step(
        "reasoning-window-store-file-open",
        "end",
        Some(file_step.elapsed()),
    );
    // #433: the reasoning gate is answered BEFORE the node is touched. A gate-off session must
    // perform zero node reads and upload nothing, so the node store (and the one-time migration
    // that would read and upload every local lesson) is not built at all.
    if !gate_on {
        return fallback;
    }
    match node {
        None => fallback,
        Some(node) => {
            let build_step = std::time::Instant::now();
            crate::startup_overlap::log_step("reasoning-window-store-node-build", "start", None);
            let store = Arc::new(NodeLessonStore::new(node, Arc::clone(&fallback)));
            crate::startup_overlap::log_step(
                "reasoning-window-store-node-build",
                "end",
                Some(build_step.elapsed()),
            );
            let migrate_step = std::time::Instant::now();
            crate::startup_overlap::log_step("reasoning-window-store-migrate", "start", None);
            let migrated = store.migrate_from_file(scope);
            if let Err(err) = migrated {
                jack_provider::debug::log(&format!(
                    "#397: lesson migration from the file store did not complete: {err}"
                ));
            }
            // #428: the `end` line lands on BOTH outcomes, so a failed migration still shows its
            // elapsed time rather than a `start` with no closing line in the log.
            crate::startup_overlap::log_step(
                "reasoning-window-store-migrate",
                "end",
                Some(migrate_step.elapsed()),
            );
            store
        }
    }
}

/// An in-memory [`LessonNode`] for tests: returns increasing `mem-N` ids, keeps rows in order,
/// and records every outcome report it is handed (so the id the store mints is proven usable).
#[cfg(test)]
pub(crate) struct MemoryLessonNode {
    rows: Mutex<Vec<(String, String)>>,
    outcomes: Mutex<Vec<(String, String)>>,
    next: AtomicU64,
}

#[cfg(test)]
impl MemoryLessonNode {
    pub(crate) fn new() -> Self {
        Self {
            rows: Mutex::new(Vec::new()),
            outcomes: Mutex::new(Vec::new()),
            next: AtomicU64::new(0),
        }
    }

    /// Accept an outcome report for a minted memory id (the node's `POST
    /// /v1/memory/{id}/outcome`): `false` for an id the node never wrote.
    pub(crate) fn report_outcome(&self, memory_id: &str, outcome: &str) -> bool {
        let known = self
            .rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|(id, _)| id == memory_id);
        if !known {
            return false;
        }
        self.outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((memory_id.to_string(), outcome.to_string()));
        true
    }

    pub(crate) fn rows(&self) -> Vec<(String, String)> {
        self.rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The outcome reports the node accepted, as `(memory_id, outcome)` pairs.
    pub(crate) fn outcomes(&self) -> Vec<(String, String)> {
        self.outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(test)]
impl LessonNode for MemoryLessonNode {
    fn write_memory(&self, _domain: &str, content: &str) -> Result<String, StoreError> {
        let id = format!("mem-{}", self.next.fetch_add(1, Ordering::SeqCst) + 1);
        self.rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((id.clone(), content.to_string()));
        Ok(id)
    }

    fn list_memories(&self, _domain: &str) -> Result<Vec<(String, String)>, StoreError> {
        Ok(self.rows())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> LessonScope {
        LessonScope {
            project: "jack".into(),
            role: "dev".into(),
            domain: "recovery".into(),
        }
    }

    fn lesson() -> Lesson {
        Lesson {
            id: "l0".into(),
            cue: "when the prompt is too long".into(),
            instruction: "PREFER narrow".into(),
            prefer: Some("narrow".into()),
            avoid: None,
            stored_rank: 0,
        }
    }

    /// A second lesson, so a generation's lesson set is not a single row: "the lessons were
    /// already written" is then not a one-row coincidence.
    fn second_lesson() -> Lesson {
        Lesson {
            id: "l1".into(),
            cue: "when the file read is large".into(),
            instruction: "PREFER chunked reads".into(),
            prefer: Some("chunked".into()),
            avoid: None,
            stored_rank: 1,
        }
    }

    /// The parsed JSON records of a node's domain rows, in storage order.
    fn node_records(rows: &[(String, String)]) -> Vec<Value> {
        rows.iter()
            .filter_map(|(_id, content)| serde_json::from_str(content).ok())
            .collect()
    }

    /// The `record` tag of a parsed node record.
    fn record_of(value: &Value) -> Option<&str> {
        value.get("record").and_then(Value::as_str)
    }

    fn store(node: Arc<MemoryLessonNode>, dir: &std::path::Path) -> NodeLessonStore {
        NodeLessonStore::new(node, Arc::new(LessonFileStore::open(dir.to_path_buf())))
    }

    fn store_flaky(node: Arc<FlakyNode>, dir: &std::path::Path) -> NodeLessonStore {
        NodeLessonStore::new(node, Arc::new(LessonFileStore::open(dir.to_path_buf())))
    }

    #[test]
    fn a_generation_round_trips_with_node_memory_ids() {
        let dir = tempdir::TempDir::new("lessons-node-roundtrip").unwrap();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        let scope = scope();

        let stored = store
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        assert_eq!(stored.gen, 1);
        assert_eq!(stored.lessons.len(), 1);
        assert!(
            stored.lessons[0].id.starts_with("mem-"),
            "the lesson id must be the node memory id, got {}",
            stored.lessons[0].id
        );

        let read = store.generations(&scope).unwrap();
        assert_eq!(read, vec![stored.clone()]);
        assert_eq!(read[0].lessons[0].id, stored.lessons[0].id);
        assert!(
            node.rows().iter().any(|(id, content)| {
                id == &stored.lessons[0].id && content.contains("\"record\":\"lesson\"")
            }),
            "the lesson must be a real memory row in the lesson domain"
        );

        let pointer = LessonPointer {
            scope: scope.clone(),
            live: 1,
            best: 1,
        };
        store.commit_pointer(&pointer, None).unwrap();
        assert_eq!(store.pointer(&scope).unwrap(), Some(pointer));
    }

    #[test]
    fn trial_and_status_fold_last_write_wins_on_the_node() {
        let dir = tempdir::TempDir::new("lessons-node-fold").unwrap();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        let scope = scope();

        store
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        let trial = store.bump_trial(&scope, 1, 1, 2, 1).unwrap();
        assert_eq!(trial.tasks, 2);
        let trial = store.bump_trial(&scope, 1, 1, 1, 1).unwrap();
        assert_eq!(trial.successes, 2);
        assert_eq!(trial.tasks, 3);
        assert_eq!(store.trial_of(&scope, 1).unwrap(), trial);

        let paired = PairedOutcome {
            incumbent_gen: None,
            incumbent: None,
            candidate: jack_core::reasoning::Attempt {
                outcome: jack_graph::choice::Outcome::Completed,
                steps: 3,
            },
        };
        store
            .put_status(&scope, 1, GenerationStatus::Adopted, Some(paired))
            .unwrap();
        assert_eq!(
            store.status_of(&scope, 1).unwrap(),
            GenerationStatus::Adopted
        );
        assert_eq!(store.paired_of(&scope, 1).unwrap(), Some(paired));
    }

    #[test]
    fn migrate_from_file_copies_existing_jsonl_once() {
        let dir = tempdir::TempDir::new("lessons-node-migrate").unwrap();
        let scope = scope();
        let file_only = LessonFileStore::open(dir.path().to_path_buf());
        let generation = Generation::new(1, vec![lesson()], None, 8).unwrap();
        file_only.put_generation(&scope, &generation).unwrap();
        let pointer = LessonPointer {
            scope: scope.clone(),
            live: 1,
            best: 1,
        };
        file_only.put_pointer(&pointer).unwrap();

        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        assert_eq!(store.migrate_from_file(&scope).unwrap(), 1);
        let migrated = store.generations(&scope).unwrap();
        assert_eq!(migrated.len(), 1);
        assert!(migrated[0].lessons[0].id.starts_with("mem-"));
        assert_eq!(store.pointer(&scope).unwrap(), Some(pointer));

        // Second run finds the pointer already on the node and does nothing.
        assert_eq!(store.migrate_from_file(&scope).unwrap(), 0);
        assert_eq!(store.generations(&scope).unwrap(), migrated);
    }

    /// **#880 H1: the cold-start borrow never fired in a live session.**
    ///
    /// `borrowed_lessons` asks the store to enumerate its scopes, and the trait default for that is
    /// `Ok(vec![])`. A file store overrides it; this node store — the one a live session with a SAGE
    /// node actually gets — did not, so every live cold start saw an empty candidate list and
    /// borrowed nothing. The benchmark could not reach the feature at all.
    ///
    /// Named for the MIRROR because that is the only path it crosses: `scopes` is mirror-only (the
    /// wire has no listing route), so this passes with the node holding nothing and says nothing
    /// about a node-only scope. That scope is the known limit — `put_generation` swallows its mirror
    /// write, so one whose mirror step failed is on the node and never offered. The offline twin
    /// below is what pins the node being down without breaking the enumeration.
    #[test]
    fn a_node_store_enumerates_the_scopes_the_mirror_holds() {
        let dir = tempdir::TempDir::new("lessons-node-scopes").unwrap();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        let donor = LessonScope {
            project: "elsewhere".into(),
            role: "dev".into(),
            domain: "recovery".into(),
        };
        let generation = Generation::new(1, vec![lesson()], None, 8).unwrap();
        store.put_generation(&donor, &generation).unwrap();

        assert_eq!(
            store.scopes().expect("a reachable node store enumerates"),
            vec![donor],
            "a scope the mirror holds must be offered to the borrow"
        );
    }

    /// #880 H1, the offline half: an unreachable node must not turn a cold start into an error.
    ///
    /// The enumeration must answer from the file mirror when the node fails, exactly as
    /// `generations` and `pointer` already do.
    #[test]
    fn a_node_store_enumerates_from_the_mirror_when_the_node_is_down() {
        let dir = tempdir::TempDir::new("lessons-node-scopes-offline").unwrap();
        let donor = LessonScope {
            project: "elsewhere".into(),
            role: "dev".into(),
            domain: "recovery".into(),
        };
        let generation = Generation::new(1, vec![lesson()], None, 8).unwrap();
        // Seed the mirror as an offline run would have left it.
        LessonFileStore::open(dir.path().to_path_buf())
            .put_generation(&donor, &generation)
            .unwrap();

        // Every write on this node fails, so it is down for the whole test.
        let store = store_flaky(Arc::new(FlakyNode::new(1)), dir.path());
        assert!(
            store.put_generation(&donor, &generation).is_err(),
            "the node must really be down, or this test proves nothing"
        );
        assert_eq!(store.scopes().unwrap(), vec![donor]);
    }

    #[test]
    fn open_lesson_store_without_a_node_is_the_file_store() {
        let dir = tempdir::TempDir::new("lessons-node-offline").unwrap();
        let scope = scope();
        let store = open_lesson_store(dir.path().to_path_buf(), None, &scope, true);
        let generation = Generation::new(1, vec![lesson()], None, 8).unwrap();
        store.put_generation(&scope, &generation).unwrap();
        assert_eq!(store.generations(&scope).unwrap(), vec![generation]);
    }

    /// A node that RECORDS every request it is handed, so "no lesson request" is measured rather
    /// than assumed (the #433 contract).
    #[derive(Default)]
    struct RecordingNode {
        requests: Mutex<Vec<(&'static str, String)>>,
    }

    impl RecordingNode {
        fn requests(&self) -> Vec<(&'static str, String)> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    impl LessonNode for RecordingNode {
        fn write_memory(&self, domain: &str, content: &str) -> Result<String, StoreError> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("write", format!("{domain} {content}")));
            Ok("mem-1".to_string())
        }

        fn list_memories(&self, domain: &str) -> Result<Vec<(String, String)>, StoreError> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("list", domain.to_string()));
            Ok(Vec::new())
        }
    }

    /// #433: with the reasoning gate OFF a local file store that has generations AND a pointer
    /// (the exact shape `migrate_from_file` uploads) must open as the file store alone and make
    /// ZERO node requests — no pointer read, no generation write, no upload.
    #[test]
    fn a_gate_off_open_makes_no_node_request() {
        let dir = tempdir::TempDir::new("lessons-node-gate-off").unwrap();
        let scope = scope();
        let file_only = LessonFileStore::open(dir.path().to_path_buf());
        let generation = Generation::new(1, vec![lesson()], None, 8).unwrap();
        file_only.put_generation(&scope, &generation).unwrap();
        file_only
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        let node = Arc::new(RecordingNode::default());
        let store = open_lesson_store(dir.path().to_path_buf(), Some(node.clone()), &scope, false);
        assert!(
            node.requests().is_empty(),
            "a gate-off open must make no node request, got {:?}",
            node.requests()
        );
        assert_eq!(
            store.generations(&scope).unwrap(),
            vec![generation],
            "the file store is still the store a gate-off session reads"
        );
        assert!(
            node.requests().is_empty(),
            "reading lessons through the gate-off store touches the file store only, got {:?}",
            node.requests()
        );
    }

    /// #433 non-vacuity: the SAME shape with the gate ON does upload (the migration runs), so the
    /// zero-request assertion above is proven able to fail.
    #[test]
    fn a_gate_on_open_migrates_and_requests_the_node() {
        let dir = tempdir::TempDir::new("lessons-node-gate-on").unwrap();
        let scope = scope();
        let file_only = LessonFileStore::open(dir.path().to_path_buf());
        let generation = Generation::new(1, vec![lesson()], None, 8).unwrap();
        file_only.put_generation(&scope, &generation).unwrap();
        file_only
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        let node = Arc::new(RecordingNode::default());
        let _store = open_lesson_store(dir.path().to_path_buf(), Some(node.clone()), &scope, true);
        assert!(
            !node.requests().is_empty(),
            "a gate-on open must migrate and request the node — otherwise the gate-off test is \
             vacuous"
        );
        assert!(
            node.requests().iter().any(|(kind, _)| *kind == "write"),
            "the gate-on migration writes the local lessons to the node, got {:?}",
            node.requests()
        );
    }

    /// #397: the node id a lesson carries is the id an outcome report can name — the node accepts
    /// the report (2xx) and records a row against it.
    #[test]
    fn a_node_minted_lesson_id_takes_an_outcome_report() {
        let dir = tempdir::TempDir::new("lessons-node-outcome").unwrap();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        let scope = scope();

        let stored = store
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        let id = stored.lessons[0].id.clone();

        assert!(
            node.report_outcome(&id, "helped"),
            "an outcome report against the lesson's node id must be accepted, got {id}"
        );
        assert_eq!(
            node.outcomes(),
            vec![(id.clone(), "helped".to_string())],
            "the accepted report must land as a memory_outcomes row"
        );
    }

    /// #397: a node that refuses the Nth write, so a migration that fails part-way can be driven.
    struct FlakyNode {
        inner: MemoryLessonNode,
        writes: AtomicU64,
        /// Fail on the write with this 1-based index; 0 lets every write through.
        fail_at: AtomicU64,
    }

    impl FlakyNode {
        fn new(fail_at: u64) -> Self {
            Self {
                inner: MemoryLessonNode::new(),
                writes: AtomicU64::new(0),
                fail_at: AtomicU64::new(fail_at),
            }
        }

        fn allow_all(&self) {
            self.fail_at.store(0, Ordering::SeqCst);
        }
    }

    impl LessonNode for FlakyNode {
        fn write_memory(&self, domain: &str, content: &str) -> Result<String, StoreError> {
            let n = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
            if n == self.fail_at.load(Ordering::SeqCst) {
                return Err(StoreError::Io("503 fenced (simulated)".into()));
            }
            self.inner.write_memory(domain, content)
        }

        fn list_memories(&self, domain: &str) -> Result<Vec<(String, String)>, StoreError> {
            self.inner.list_memories(domain)
        }
    }

    /// #397 RED: a 503 on the second generation used to return `Err` before the pointer was
    /// written, leaving every lane on `no-live-lessons`. A partial failure must still publish a
    /// pointer naming what committed, and the next run must resume and complete the migration.
    #[test]
    fn a_partial_migration_publishes_what_committed_and_resumes() {
        let dir = tempdir::TempDir::new("lessons-node-partial-migrate").unwrap();
        let scope = scope();
        let file_only = LessonFileStore::open(dir.path().to_path_buf());
        let g1 = Generation::new(1, vec![lesson()], None, 8).unwrap();
        let g2 = Generation::new(2, vec![lesson()], None, 8).unwrap();
        file_only.put_generation(&scope, &g1).unwrap();
        file_only.put_generation(&scope, &g2).unwrap();
        file_only
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 2,
                best: 2,
            })
            .unwrap();

        // Generation 1 takes two writes (its lesson, then its generation record), so the 3rd
        // write is generation 2's lesson — the failure a fenced 503 produces mid-migration.
        let node = Arc::new(FlakyNode::new(3));
        let store = store_flaky(Arc::clone(&node), dir.path());
        assert!(
            store.migrate_from_file(&scope).is_err(),
            "the refused generation must still be reported"
        );

        let pointer = store
            .pointer(&scope)
            .unwrap()
            .expect("a partial migration must still publish a pointer for what committed");
        assert_eq!(
            pointer.live, 1,
            "the published pointer may only name the generation the node holds"
        );
        assert_eq!(store.generations(&scope).unwrap().len(), 1);

        // The next run resumes the missing generation and finishes the migration.
        node.allow_all();
        assert_eq!(
            store.migrate_from_file(&scope).unwrap(),
            1,
            "the resumed run must migrate the generation the failed one left behind"
        );
        assert_eq!(store.generations(&scope).unwrap().len(), 2);
        assert_eq!(store.pointer(&scope).unwrap().map(|p| p.live), Some(2));
    }

    /// #428: a failed generation re-uploads its already-written lessons as NEW memories, so the
    /// domain accumulates orphan rows that count against the node's 200-row LIST cap.
    ///
    /// `write_generation_to_node` writes each lesson as its own memory FIRST and the generation
    /// record LAST; the generation record is the ONLY completion witness `migrate_from_file` has.
    /// If the write fails after the lessons but before the generation record (here: `FlakyNode`
    /// fails on write 3, the generation record, after the two lesson rows of the set), the next
    /// `migrate_from_file` sees the generation as `pending` (no record -> its `gen` is not in
    /// `node_generations`) and re-uploads the set's lessons as brand-new memories, while the first
    /// attempt's lesson rows stay behind in the lesson domain as unreferenced orphans. The node's
    /// `GET /v1/memory/list` for the domain is capped at 200 rows (`LESSON_LIST_LIMIT`,
    /// `crates/jack-sage/src/wire.rs:6007`, with no pagination) and those orphans are counted
    /// against it — so a repeatedly failed migration can crowd the very list that decides "done"
    /// out of its own completion witness. (The cap itself is NOT tested here; that trace is still
    /// pending.)
    ///
    /// Assertion: after a failed first run and a resumed run, the node's lesson-domain rows must
    /// contain exactly ONE copy of each lesson of the generation. Before the fix there were TWO;
    /// the fix keys each lesson row on its `(gen, position)` so the resumed run adopts the rows
    /// the failed attempt already wrote, ids included.
    #[test]
    fn a_resumed_migration_does_not_upload_a_second_copy_of_the_lessons_it_already_wrote() {
        let dir = tempdir::TempDir::new("lessons-node-orphan-lessons").unwrap();
        let scope = scope();
        let file_only = LessonFileStore::open(dir.path().to_path_buf());
        let g1 = Generation::new(1, vec![lesson(), second_lesson()], None, 8).unwrap();
        file_only.put_generation(&scope, &g1).unwrap();
        file_only
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        // Writes 1 and 2 are generation 1's two lesson rows; write 3 is its generation record. Failing
        // on 3 is exactly "the lessons landed, the completion witness did not" — a fenced 503 in the
        // window between them.
        let node = Arc::new(FlakyNode::new(3));
        let store = store_flaky(Arc::clone(&node), dir.path());
        assert!(
            store.migrate_from_file(&scope).is_err(),
            "the refused generation record must still be reported"
        );
        let lesson_rows_after_failure = node_records(&node.inner.rows())
            .iter()
            .filter(|value| record_of(value) == Some("lesson"))
            .count();
        assert_eq!(
            lesson_rows_after_failure, 2,
            "the two lesson rows must have landed before the record write failed, got \
             {lesson_rows_after_failure}"
        );

        // The next start resumes the missing generation.
        node.allow_all();
        store
            .migrate_from_file(&scope)
            .expect("the resumed run must complete the generation the failed one left behind");

        let rows = node_records(&node.inner.rows());
        for cue in [lesson().cue, second_lesson().cue] {
            let copies = rows
                .iter()
                .filter(|value| {
                    record_of(value) == Some("lesson")
                        && value.get("when").and_then(Value::as_str) == Some(cue.as_str())
                })
                .count();
            assert_eq!(
                copies, 1,
                "#428: a resumed migration must leave exactly ONE copy of lesson {cue:?} in the \
                 node's lesson domain — today the first attempt's row stays as an orphan and the \
                 resumed run uploads a second copy (got {copies})"
            );
        }
        assert_eq!(
            rows.iter()
                .filter(|value| record_of(value) == Some("lesson"))
                .count(),
            2,
            "#428: the lesson domain must hold one row per lesson of the generation, got {rows:#?}"
        );
    }

    /// #428: a generation whose record committed but whose trial/status carry failed is never
    /// retried, so its score identity silently degrades to the all-zero default / `Candidate`.
    ///
    /// The trial and status carry runs INSIDE the pending-generation closure of
    /// `migrate_from_file`. If `put_trial` fails after `write_generation_to_node` succeeded, the
    /// closure returns `Err`, the generation is not pushed to `committed` and the whole call returns
    /// `Err` — but the generation record IS on the node. On the next run the committed/pending split
    /// marks that generation `committed` on the record alone, so it is never in `pending`, so its
    /// trial and status are never carried again. The generation was measured (`Trial` non-default,
    /// status `Adopted` with a `PairedOutcome`) and the node holds neither.
    ///
    /// Assertion: after a resumed `migrate_from_file`, the node holds the generation's trial —
    /// a `record: "trial"` row for that gen with the same values — and its status. Before the fix
    /// it did not: the carry was skipped because the generation read as `committed`; the fix
    /// retries the missing carry for every committed generation.
    #[test]
    fn a_committed_generation_whose_trial_and_status_carry_failed_is_retried() {
        let dir = tempdir::TempDir::new("lessons-node-lost-carry").unwrap();
        let scope = scope();
        let file_only = LessonFileStore::open(dir.path().to_path_buf());
        let g1 = Generation::new(1, vec![lesson(), second_lesson()], None, 8).unwrap();
        file_only.put_generation(&scope, &g1).unwrap();
        let trial = Trial {
            successes: 2,
            tasks: 5,
            matched_tasks: 3,
        };
        file_only.put_trial(&scope, 1, trial).unwrap();
        let paired = PairedOutcome {
            incumbent_gen: None,
            incumbent: None,
            candidate: jack_core::reasoning::Attempt {
                outcome: jack_graph::choice::Outcome::Completed,
                steps: 4,
            },
        };
        file_only
            .put_status(&scope, 1, GenerationStatus::Adopted, Some(paired))
            .unwrap();
        file_only
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        // Writes 1 and 2 are the two lesson rows, 3 the generation record, and 4 the trial carry:
        // failing on 4 leaves the generation record committed with its score carry lost.
        let node = Arc::new(FlakyNode::new(4));
        let store = store_flaky(Arc::clone(&node), dir.path());
        assert!(
            store.migrate_from_file(&scope).is_err(),
            "the refused trial carry must still be reported"
        );
        assert!(
            node_records(&node.inner.rows()).iter().any(|value| {
                record_of(value) == Some("generation")
                    && value.get("gen").and_then(Value::as_u64) == Some(1)
            }),
            "the generation record must already be on the node — premise of the defect"
        );

        // The next start resumes. The record is present, so the split calls the generation
        // `committed` and never re-enters the closure that carries its trial and status.
        node.allow_all();
        store
            .migrate_from_file(&scope)
            .expect("the resumed run must not fail");

        let rows = node_records(&node.inner.rows());
        let trial_rows: Vec<&Value> = rows
            .iter()
            .filter(|value| {
                record_of(value) == Some("trial")
                    && value.get("gen").and_then(Value::as_u64) == Some(1)
            })
            .collect();
        assert!(
            !trial_rows.is_empty(),
            "#428: a generation whose record committed but whose trial carry failed must have its \
             trial carried on the resumed run; today no `record: \"trial\"` row for gen 1 exists \
             and the score degrades to the all-zero default — rows: {rows:#?}"
        );
        let carried = trial_rows.last().copied().unwrap();
        assert_eq!(
            carried.get("successes").and_then(Value::as_u64),
            Some(trial.successes),
            "#428: the carried trial must keep its successes"
        );
        assert_eq!(
            carried.get("tasks").and_then(Value::as_u64),
            Some(trial.tasks),
            "#428: the carried trial must keep its tasks"
        );
        assert_eq!(
            carried.get("matched_tasks").and_then(Value::as_u64),
            Some(trial.matched_tasks),
            "#428: the carried trial must keep its matched_tasks"
        );

        let status_rows: Vec<&Value> = rows
            .iter()
            .filter(|value| {
                record_of(value) == Some("status")
                    && value.get("gen").and_then(Value::as_u64) == Some(1)
            })
            .collect();
        assert!(
            !status_rows.is_empty(),
            "#428: the generation's status carry failed after its record committed, so the resumed \
             run must carry it too; today no `record: \"status\"` row for gen 1 exists and the \
             generation reads back as Candidate — rows: {rows:#?}"
        );
        assert_eq!(
            status_rows
                .last()
                .and_then(|value| value.get("status").and_then(Value::as_str)),
            Some(GenerationStatus::Adopted.as_str()),
            "#428: the carried status must be the generation's own"
        );
    }

    /// #428: the store open emits its three sub-steps to the `--debug` sink with a matching
    /// start/end pair, so a rolled lane's log names which part of `reasoning-window-store` was
    /// slow instead of showing a silent gap. Gated `live-transport` because the shared capture
    /// helper lives beside the transport-gated `adopt_probe` test.
    #[cfg(feature = "live-transport")]
    #[test]
    fn open_lesson_store_logs_its_sub_steps() {
        // The sink is process-wide and FIRST-WINS, so prime it before the open below logs.
        let _ = crate::deferred::tests::captured_lines();
        let dir = tempdir::TempDir::new("lessons-node-substeps").unwrap();
        let scope = scope();
        let file_only = LessonFileStore::open(dir.path().to_path_buf());
        let generation = Generation::new(1, vec![lesson()], None, 8).unwrap();
        file_only.put_generation(&scope, &generation).unwrap();
        file_only
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        let node = Arc::new(MemoryLessonNode::new());
        let _store = open_lesson_store(dir.path().to_path_buf(), Some(node), &scope, true);

        let lines = crate::deferred::tests::captured_lines();
        for step in [
            "reasoning-window-store-file-open",
            "reasoning-window-store-node-build",
            "reasoning-window-store-migrate",
        ] {
            let start = format!("jack-startup-step: step={step} phase=start");
            let end_prefix = format!("jack-startup-step: step={step} phase=end elapsed_ms=");
            assert!(
                lines.iter().any(|line| line == &start),
                "missing the start line for {step}; captured {lines:#?}"
            );
            assert!(
                lines.iter().any(|line| line.starts_with(&end_prefix)),
                "missing the end line for {step}; captured {lines:#?}"
            );
        }
    }
}
