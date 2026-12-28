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
//! ## The file is the store, the node is the copy
//!
//! #957 inverted the old arrangement. The node used to be authoritative and the file the mirror, so
//! every read and every write crossed the network — a slow or down node stalled the turn. Now a
//! session reads and writes the [`LessonFileStore`] alone, with no node read on any store path, and
//! the node is brought level in the BACKGROUND: at session start (pull the complete sets the file
//! lacks, then push what the node lacks) and after a write. Neither is joined from the turn.
//!
//! What that costs is the copy being behind: a write is in the file the moment it lands and on the
//! node a moment later, so a peer lane can read a set a beat after this one committed it. That is
//! the trade the issue takes, and the owed-copy markers under `lessons/health` are what make a copy
//! still owed visible to `jack vitals` instead of silent.
//!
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
    CountRecord, FailureRecord, Generation, GenerationStatus, Lesson, LessonFileStore,
    LessonPointer, LessonScope, LessonStorage, PairedOutcome, StoreError, Trial,
    JACK_LESSONS_PER_SET,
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

    /// Every memory in `domain`, in storage order, as `(memory_id, content)`, and whether the read
    /// reached the domain's END.
    ///
    /// #968 p1: the boolean is not decoration. `false` means the rows are a FRONT SLICE — the
    /// newest rows, since the route answers newest-first — so the pull may keep them, but a push
    /// against them would miss every set that sits behind the cut and write the same sets again.
    ///
    /// # Errors
    ///
    /// [`StoreError::Io`] when the node is unreachable or refuses the read.
    fn list_memories(&self, domain: &str) -> Result<(Vec<(String, String)>, bool), StoreError>;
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

/// The node-backed store: the FILE is the store, the NODE is a copy.
///
/// #957: a running session reads and writes the file store only — no node read sits on the path of
/// `generations`, `pointer`, `trial_of`, `status_of`, `paired_of`, `put_*`, `bump_trial`,
/// `commit_pointer` or `append_generation`. The node is touched at two moments: at session start,
/// in the background (pull the complete sets the file lacks, then push what the node lacks), and
/// after a write, in the background. Neither is joined from the turn.
pub struct NodeLessonStore {
    node: Arc<dyn LessonNode>,
    fallback: Arc<LessonFileStore>,
    /// Serialises `append_generation` within this process: the number is chosen by the file store
    /// under its own lock, and this keeps two appends in one process from interleaving the read of
    /// the chosen number with the record write.
    write_lock: Mutex<()>,
    /// #957: the background copy queue — one worker, never joined from the turn.
    push: Arc<Push>,
}

/// The push queue. `pending` holds at most one entry per scope, so a burst of writes to one scope
/// collapses into a single copy.
struct Push {
    inner: Mutex<PushState>,
    cv: std::sync::Condvar,
}

#[derive(Default)]
struct PushState {
    pending: Vec<LessonScope>,
    /// Scopes the pull half has already run for in this process; the push half runs for all.
    pulled: Vec<LessonScope>,
    running: bool,
    stopped: bool,
    started: bool,
}

/// The directory the owed-copy and file-fault markers live in, under the lessons root.
///
/// A subdirectory of its own, not siblings inside the root: `LessonFileStore::scopes` walks the root
/// for `.lessons.jsonl` names, and a directory keeps the markers out of that walk entirely.
pub const HEALTH_DIR: &str = "health";

fn health_dir(root: &std::path::Path) -> std::path::PathBuf {
    root.join(HEALTH_DIR)
}

/// The scope file's own name, so a marker names exactly the scope whose copy it is about.
fn marker_name(scope: &LessonScope) -> String {
    let empty = LessonFileStore::open(std::path::PathBuf::new());
    empty
        .path_for(scope)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| scope.lesson_domain())
}

/// #957: record that `scope` has a copy owed to the node, stamped with when it was queued.
///
/// A file rather than queue state because the queue dies with the process: a copy still owed after a
/// kill must be visible to `jack vitals` on the next start. Best-effort — a marker that will not write
/// must never fail a write the file already holds.
pub fn pending_marker(root: &std::path::Path, scope: &LessonScope) {
    let dir = health_dir(root);
    // #964 M5: the health tree is owner only like the scope files it reports on — `0700` folders,
    // `0600` markers, through the same choke point.
    let _ = jack_config::create_private_dir_all(&dir);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // #964 L1: through a temp file and a rename, not `fs::write` in place. The write is outside the
    // scope's lock, so an in-place one is readable EMPTY or half-written for an instant — and `parse`
    // then drops the scope from the stale list for that instant, exactly the report this file feeds.
    write_atomically(
        &dir.join(format!("{}.owed", marker_name(scope))),
        stamp.to_string().as_bytes(),
    );
}

/// #964 L1: write `body` to `path` by way of a temp file in the same directory and a rename, so a
/// concurrent reader sees the old content or the new and never a partial file.
///
/// Same directory, because a rename is only atomic within one filesystem. Best-effort like every
/// other marker write: the caller is a health report and must never fail a turn.
fn write_atomically(path: &std::path::Path, body: &[u8]) {
    use std::io::Write as _;
    let Some(name) = path.file_name() else {
        return;
    };
    // #968 LOW: a PER-PID temp. The name used to be fixed, so two processes marking the same scope
    // opened the same path and both renamed it — the loser could publish the other's half-written
    // body. Only the row count is at stake (the state is re-derived on the next walk), but a unique
    // temp makes the rename publish a whole file.
    let temp = path.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    // #964 fc33 p3: the TEMP file is owner only too, not just the marker it becomes — it holds the
    // same content and lives in the same folder, so a `0644` temp would be the leak the folder and
    // the rename are there to close. `open_private_truncate` narrows an existing one on its handle.
    let Ok(mut file) = jack_config::open_private_truncate(&temp) else {
        return;
    };
    if file.write_all(body).is_ok() {
        let _ = std::fs::rename(&temp, path);
    }
}

/// #957: the copy owed for `scope` landed, so its marker goes.
pub fn clear_pending_marker(root: &std::path::Path, scope: &LessonScope) {
    let _ = std::fs::remove_file(health_dir(root).join(format!("{}.owed", marker_name(scope))));
}

/// #968 p2: record that `scope`'s node domain was NOT read to its end.
///
/// This is the one durable sign that a walk was cut — the walk itself is stateless now (p1), so
/// nothing resumes and nothing else carries the fact. It lives here, with the owed and fault markers,
/// under the lessons `health/` folder and through the same owner-only choke point: the SAGE node's
/// own `~/.jack/sage` is not where lesson health belongs and goes past `JACK_CONFIG_DIR`.
///
/// The body is the row count seen, for the vitals text. Best-effort like every other marker.
pub fn pull_incomplete_marker(root: &std::path::Path, scope: &LessonScope, rows: usize) {
    let dir = health_dir(root);
    let _ = jack_config::create_private_dir_all(&dir);
    write_atomically(
        &dir.join(format!("{}.pull", marker_name(scope))),
        rows.to_string().as_bytes(),
    );
}

/// #968: the next COMPLETE walk of `scope` clears the mark.
pub fn clear_pull_marker(root: &std::path::Path, scope: &LessonScope) {
    let _ = std::fs::remove_file(health_dir(root).join(format!("{}.pull", marker_name(scope))));
}

/// #968 LOW: how long a marker whose scope FILE is absent is kept before it is dropped.
///
/// The file has to be allowed to be absent, because a cut read that pulls nothing writes no file: the
/// marker is the only thing on disk for that scope until a set arrives. So the absence alone cannot
/// mean staleness — only an absence that has lasted. A scope deleted or renamed leaves its marker
/// untouched, so the age is what separates the two.
const STALE_PULL_MARKER: std::time::Duration = std::time::Duration::from_secs(600);

/// #968: the scopes whose last node read was cut, as `(scope name, rows seen)`.
///
/// Cleared only by a complete walk, so this stands until the node is read out — which is what makes it
/// a faithful "the node has not been read whole" signal rather than a transient.
///
/// #968 LOW: a marker older than [`STALE_PULL_MARKER`] whose scope FILE is gone (deleted, or a lane
/// renamed) is dropped here. Nothing walks a scope that has no file, so no later read would ever
/// clear it, and vitals would warn about it forever. The name is the scope file's own, so
/// `root.join(name)` is the file it belongs to.
pub fn incomplete_pulls(root: &std::path::Path) -> Vec<(String, u64)> {
    let dir = health_dir(root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut cut = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".pull")) else {
            continue;
        };
        // #968 sec p1: the scope FILE alone is not the test for "live". The mark is renewed only by
        // a WRITE and never by a start, so a scope whose only recent change was an outbound copy
        // sits on an old mtime while its cut is still in force — the age test alone dropped the sign
        // and vitals stopped warning about a hold that was real. The `.owed` marker is the second
        // sign of life: a scope still owing the node a copy is live even with its file gone. Only
        // with BOTH signs absent, and the age past the window, is the marker a leftover.
        let owed = dir.join(format!("{}.owed", name));
        if !root.join(name).exists() && !owed.exists() && marker_is_stale(&entry) {
            // Best-effort: the marker is inert either way, so a failed unlink only keeps a stale row.
            let _ = std::fs::remove_file(entry.path());
            jack_provider::debug::log(&format!(
                "#968: dropped the pull marker of `{name}` — no scope file, no owed set, and older \
                 than {}s",
                STALE_PULL_MARKER.as_secs()
            ));
            continue;
        }
        let rows = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|body| body.trim().parse().ok())
            .unwrap_or(0);
        cut.push((name.to_string(), rows));
    }
    cut.sort();
    cut
}

/// Whether `entry` is older than [`STALE_PULL_MARKER`]. An mtime we cannot read counts as NOT stale,
/// so an unreadable stamp keeps the marker rather than dropping a live one.
fn marker_is_stale(entry: &std::fs::DirEntry) -> bool {
    entry
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > STALE_PULL_MARKER)
}

/// #957: copies owed for longer than `max_age`, oldest first, as `(scope name, age in seconds)`.
///
/// A copy owed for less than the window is the ordinary state of a background queue, so only a
/// longer one is reported: it means the node has not taken this file's sets for that long.
pub fn stale_pending_copies(
    root: &std::path::Path,
    max_age: std::time::Duration,
) -> Vec<(String, u64)> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Ok(entries) = std::fs::read_dir(health_dir(root)) else {
        return Vec::new();
    };
    let mut stale = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".owed")) else {
            continue;
        };
        let Ok(body) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(since) = body.trim().parse::<u64>() else {
            continue;
        };
        let age = now.saturating_sub(since);
        if age > max_age.as_secs() {
            stale.push((name.to_string(), age));
        }
    }
    stale.sort_by_key(|a| std::cmp::Reverse(a.1));
    stale
}

/// #957: record that a set could NOT be written to the file — the vitals FAIL.
///
/// The file is the store, so a failed write is the one fault that loses something outright. It is kept
/// as a durable marker rather than a log line precisely because a later `jack vitals` must see it
/// without the session's log; a successful append clears it.
pub fn file_fault_marker(root: &std::path::Path, scope: &LessonScope, reason: &str) {
    let dir = health_dir(root);
    let _ = jack_config::create_private_dir_all(&dir);
    // The fault can carry a store error's text, which quotes a path — same owner-only class.
    let body = format!("{reason}\n");
    let _ = jack_config::write_private(
        &dir.join(format!("{}.fault", marker_name(scope))),
        body.as_bytes(),
    );
}

/// #957: the file-write faults still standing, as `(scope name, reason)`.
pub fn file_faults(root: &std::path::Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(health_dir(root)) else {
        return Vec::new();
    };
    let mut faults = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".fault")) else {
            continue;
        };
        // #964 L3: a regular file only. `scopes()`'s own walk takes any name, but here a directory
        // called `x.fault` would be read (and fail) as a file, and an empty one rendered as
        // `x: ` with no reason at all.
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let reason = std::fs::read_to_string(entry.path()).unwrap_or_default();
        let reason = reason.trim();
        let reason = if reason.is_empty() {
            "write failed (no reason recorded)"
        } else {
            reason
        };
        faults.push((name.to_string(), reason.to_string()));
    }
    faults.sort();
    faults
}

/// #968 H1: what a `sync_scope` did, so a caller cannot mistake "no error" for "pushed".
///
/// A cut read skips the push on purpose, so `Pushed` is the only answer that means the node holds
/// the file's sets. `Skipped` is the one the owed marker exists for, and it must survive the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncOutcome {
    /// The push ran; the node holds the file's sets.
    Pushed,
    /// The read was cut, so the push did not run and the copy is still owed.
    Skipped,
}

/// #968 M2: a domain read WITH its completeness, as a CASE.
///
/// The flag used to be the second half of a tuple, so `let (rows, _complete) = …` silently threw it
/// away — which is how the upload path kept comparing a local file against a front slice. As a match
/// the caller still has to name the case to get at the rows, and `is_complete` reads as a sentence.
enum DomainRows<T> {
    /// The walk reached the domain's end: the rows are the whole domain.
    Complete(T),
    /// The walk was cut: the rows are the front, and sets may sit behind it.
    Cut(T),
}

impl<T> DomainRows<T> {
    fn of(rows: T, complete: bool) -> Self {
        if complete {
            Self::Complete(rows)
        } else {
            Self::Cut(rows)
        }
    }

    fn rows(&self) -> &T {
        match self {
            Self::Complete(rows) | Self::Cut(rows) => rows,
        }
    }

    fn into_rows(self) -> T {
        match self {
            Self::Complete(rows) | Self::Cut(rows) => rows,
        }
    }

    fn is_complete(&self) -> bool {
        matches!(self, Self::Complete(_))
    }
}

impl NodeLessonStore {
    /// Wrap a node and the file store that is the session's only store.
    #[must_use]
    pub fn new(node: Arc<dyn LessonNode>, fallback: Arc<LessonFileStore>) -> Self {
        Self {
            node,
            fallback,
            write_lock: Mutex::new(()),
            push: Arc::new(Push {
                inner: Mutex::new(PushState::default()),
                cv: std::sync::Condvar::new(),
            }),
        }
    }

    fn push_state(&self) -> std::sync::MutexGuard<'_, PushState> {
        self.push
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// #957: queue a background copy of `scope`, starting the worker on first use.
    ///
    /// One entry per scope, so a second write while a copy runs is folded into the next pass
    /// instead of waiting for it. The turn never joins this.
    fn enqueue_push(&self, scope: &LessonScope) {
        // The pending marker is a FILE, because the queue itself dies with the process: a copy still
        // owed after a kill must be visible to `jack vitals` on the next start (#957).
        pending_marker(self.fallback.root(), scope);
        let start = {
            let mut state = self.push_state();
            if !state.pending.contains(scope) {
                state.pending.push(scope.clone());
            }
            let start = !state.started;
            state.started = true;
            start
        };
        self.push.cv.notify_all();
        if start {
            self.start_worker();
        }
    }

    /// Start the one push worker. It ends when the store is dropped and the queue drains empty.
    fn start_worker(&self) {
        let queue = Arc::clone(&self.push);
        let node = Arc::clone(&self.node);
        let fallback = Arc::clone(&self.fallback);
        std::thread::spawn(move || loop {
            let (scope, pull) = {
                let mut state = queue
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while state.pending.is_empty() && !state.stopped {
                    state = queue
                        .cv
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                let Some(scope) = state.pending.pop() else {
                    return;
                };
                state.running = true;
                // The pull is the session-start job and runs once per scope, however many pushes
                // follow. The queue owns the mark because the worker builds a fresh store per pass.
                let pull = !state.pulled.contains(&scope);
                if pull {
                    state.pulled.push(scope.clone());
                }
                (scope, pull)
            };
            let copy = NodeLessonStore::new(Arc::clone(&node), Arc::clone(&fallback));
            match copy.sync_scope(&scope, pull) {
                // #968 H1: only a push that RAN means the node holds the file's sets. A cut read
                // returns `Skipped`, and clearing the marker then would erase exactly the case the
                // marker exists for while the backlog grows.
                Ok(SyncOutcome::Pushed) => clear_pending_marker(fallback.root(), &scope),
                Ok(SyncOutcome::Skipped) => {}
                Err(err) => {
                    jack_provider::debug::log(&format!(
                        "#957: the background SAGE copy of `{}` failed ({err}); the file store holds \
                         it and the next start retries",
                        scope.lesson_domain()
                    ));
                }
            }
            let mut state = queue
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.running = false;
            queue.cv.notify_all();
        });
    }

    /// Wait for the outstanding background copies. Tests use this to keep assertions about the node
    /// deterministic; a turn does not.
    ///
    /// Test-gated for that reason: every caller is in `mod tests`, and CI also clippy-checks this
    /// crate WITHOUT `--all-targets` (`-p jack-cli --features tui`), where a test-only seam with no
    /// `#[cfg(test)]` reads as dead code.
    #[cfg(test)]
    pub fn flush_node_copy(&self) {
        let mut state = self.push_state();
        while !state.pending.is_empty() || state.running {
            state = self
                .push
                .cv
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for NodeLessonStore {
    /// #957: stop the worker WITHOUT joining it — a copy that takes 40 s must not hold the end of
    /// the session. Every write is already in the file, so the copy resumes on the next start.
    fn drop(&mut self) {
        self.push_state().stopped = true;
        self.push.cv.notify_all();
    }
}

impl NodeLessonStore {
    /// #957: PUSH one scope — everything the node lacks, from the file.
    ///
    /// **Identity is the CONTENT, not the number** (fc24 point 1). Comparing by number grew the node
    /// on every start: the same set held under two numbers was re-uploaded under a third, so six
    /// starts made six sets and a number gap on one side made the whole tail again. A set the node
    /// holds under ANY number is a set it has, and `same_set` is what decides that.
    ///
    /// What this pass has already written counts as present too, or the second copy of a set in the
    /// file would re-upload the first copy's bytes.
    ///
    /// Numbers are then only an addressing matter: under a number the node has free — or not at all,
    /// when the set is already there — the local set keeps its own number. Under a number that holds
    /// a DIFFERENT set it is renumbered to the next free one and a log line names both. The map from
    /// local number to node number is what the pointer needs (P2): the pointer must name the set's
    /// number THERE.
    ///
    /// The id write-back is why a copy cannot be fire-and-forget on the ids alone: the file minted
    /// its own `l<n>` ids when it appended the set, the real ones are the node's `memory_id`s, and
    /// only the node can hand them out. Amending the file's line with the node's ids keeps the one
    /// store that is read naming the ids the node holds.
    fn push_scope(&self, scope: &LessonScope) -> Result<(), StoreError> {
        // #964 L6: ONE listing for the whole pass, parsed twice off the same rows. Both halves below
        // need the domain's records, and asking `node_generations` here and `node_pointer` at the end
        // was two full listings per push — on the route with the row limit that matters.
        // The push only runs behind a complete pull (`sync_scope`), so the case is not re-checked
        // here — it is read through the accessor.
        let listed = self.rows_with_ids(scope)?;
        let node_id_rows = listed.rows();
        let node_rows: Vec<Value> = node_id_rows
            .iter()
            .map(|(_memory_id, value)| value.clone())
            .collect();
        let on_node = Self::generations_in(&node_rows)?;
        let mut written: Vec<Generation> = Vec::new();
        // Every number the node has taken, including the ones this pass has taken, so a renumber
        // never lands on a number a later generation of the same pass still needs.
        let mut taken: Vec<u64> = on_node
            .iter()
            .map(|stored| stored.gen)
            .chain(written.iter().map(|stored| stored.gen))
            .collect();
        let mut next_free = taken.iter().copied().max().unwrap_or(0) + 1;
        // Local number -> the number the set has on the node, for the pointer below.
        let mut there: Vec<(u64, u64)> = Vec::new();
        for generation in self.fallback.generations(scope)? {
            if let Some(hit) = on_node
                .iter()
                .chain(written.iter())
                .find(|stored| Self::same_set(stored, &generation))
            {
                there.push((generation.gen, hit.gen));
                // The set is present; the file's line is still corrected to the node's ids so the
                // store that is read names them. The FILE keeps its own number: appending the node's
                // number would leave the file holding the set twice.
                //
                // #964 H1: the amend carries the FILE's lessons with only the node's ids grafted on,
                // never the node's whole lesson list. The file is the store, so its text and its verb
                // fields win; taking the node's copy wholesale reverted a local `prefer`/`avoid`
                // flip in the store that is read, on every push.
                let node_set = on_node
                    .iter()
                    .chain(written.iter())
                    .find(|stored| Self::same_set(stored, &generation));
                if let Some(node_set) = node_set {
                    let lessons = generation
                        .lessons
                        .iter()
                        .enumerate()
                        .map(|(at, lesson)| Lesson {
                            // By position: `same_set` has just proved the two lists are equal in
                            // length and in what each lesson says and does, so position is exact.
                            id: node_set
                                .lessons
                                .get(at)
                                .map_or_else(|| lesson.id.clone(), |theirs| theirs.id.clone()),
                            ..lesson.clone()
                        })
                        .collect();
                    let _ = self.fallback.amend_generation(
                        scope,
                        &Generation {
                            gen: generation.gen,
                            lessons,
                            from_failure: generation.from_failure.clone(),
                            trial: generation.trial,
                        },
                    );
                }
                continue;
            }
            let number = if taken.contains(&generation.gen) {
                let bumped = next_free;
                next_free += 1;
                jack_provider::debug::log(&format!(
                    "#957: generation {} local to `{}` collided with a different set the node \
                     holds under the same number; written as {}",
                    generation.gen,
                    scope.lesson_domain(),
                    bumped
                ));
                bumped
            } else {
                generation.gen
            };
            taken.push(number);
            let pushed = Generation {
                gen: number,
                lessons: generation.lessons.clone(),
                from_failure: generation.from_failure.clone(),
                trial: generation.trial,
            };
            let stored = self.write_generation_with(scope, &pushed, node_id_rows)?;
            // #964 H1/L4: the amend names the FILE's number, not the node's. Under a collision the
            // two differ, and the file never allocated the number the node chose — amending with it
            // was refused as an absent generation. Only the node's ids are grafted on; the file's
            // text and verbs stay.
            let lessons = generation
                .lessons
                .iter()
                .enumerate()
                .map(|(at, lesson)| Lesson {
                    id: stored
                        .lessons
                        .get(at)
                        .map_or_else(|| lesson.id.clone(), |theirs| theirs.id.clone()),
                    ..lesson.clone()
                })
                .collect();
            self.fallback.amend_generation(
                scope,
                &Generation {
                    gen: generation.gen,
                    lessons,
                    from_failure: generation.from_failure.clone(),
                    trial: generation.trial,
                },
            )?;
            there.push((generation.gen, stored.gen));
            written.push(stored);
        }
        // P2: the pointer only when it DIFFERS from the one the node holds, and naming the number
        // the set has there. Writing it on every push was one more row per start, towards the very
        // list limit P3 is about.
        if let Some(pointer) = self.fallback.pointer(scope)? {
            let named = there
                .iter()
                .find(|(local, _node)| *local == pointer.live)
                .map(|(_local, node)| *node)
                .unwrap_or(pointer.live);
            let mut wanted = pointer.clone();
            wanted.live = named;
            if wanted.best == pointer.live {
                wanted.best = named;
            }
            // #964 L6: off the rows this pass already parsed, not a second listing.
            if Self::pointer_in(&node_rows)?.as_ref() != Some(&wanted) {
                self.write_record(scope, &wanted.to_value())?;
            }
        }
        Ok(())
    }

    /// Whether two generations of one number are the same set: same lessons in the same order, same
    /// cue, same instruction, **same verb fields**, and the same failure text.
    ///
    /// #964 H1: `prefer` and `avoid` are part of what a lesson DOES, and leaving them out made a
    /// set whose directive was flipped locally look identical to the node's older copy — the hit
    /// path then amended the file's line with the node's lessons and reverted the flip in the store
    /// that is actually read. `id` is deliberately NOT compared: ids are minted per store (`l<n>`
    /// in the file, `mem-…` on the node) and differ for the same set by construction, so they are
    /// transferred by the amend below rather than being identity.
    fn same_set(left: &Generation, right: &Generation) -> bool {
        // Both sides are compared as the store would KEEP them (#964 draw). A node set longer than
        // the domain allows is cut on the way in, so comparing it uncut made it differ from the copy
        // that cut had just produced: every start pulled it again and the file grew a set per start.
        let left = Self::as_we_store(left);
        let right = Self::as_we_store(right);
        left.lessons.len() == right.lessons.len()
            && left
                .lessons
                .iter()
                .zip(&right.lessons)
                .all(|(mine, theirs)| {
                    mine.cue == theirs.cue
                        && mine.instruction == theirs.instruction
                        && mine.prefer == theirs.prefer
                        && mine.avoid == theirs.avoid
                })
            && left.from_failure == right.from_failure
    }

    /// `generation` as the store would hold it: lessons cut to the domain's cap.
    ///
    /// #964 draw: identity has to be decided on what would be STORED, not on what the other side
    /// happens to say. The text bound is already symmetric — [`lesson_from_value`] cuts `cue` and
    /// `instruction` for a file line and a node row alike — but the lesson CAP was applied only
    /// where a set is written, so a node set over the cap never matched its own copy and each start
    /// re-pulled it. The leading lessons are kept: `stored_rank` is rank order, so the tail is what
    /// a rewrite would have dropped.
    fn as_we_store(generation: &Generation) -> Generation {
        let mut stored = generation.clone();
        stored.lessons.truncate(JACK_LESSONS_PER_SET);
        stored
    }

    /// #957: PULL one scope — a complete set on the node that the file lacks is written INTO the
    /// file, with its pointer, trial and status. Only the start of a session does this.
    ///
    /// **Identity is the CONTENT, not the number** (fc24 point 1), and it is checked against what
    /// this pass has already appended too: a node set behind a different number is the same set and
    /// must not be written a second time. Only a set neither the file nor this pass holds is pulled.
    ///
    /// "Complete" is what makes it safe: the node writes a lesson row per lesson before the
    /// generation row, so a set whose generation row is present is whole. The file's own append
    /// keeps the file's numbering honest and mints the file's ids; the node's number is only adopted
    /// when it is free here.
    fn pull_scope(&self, scope: &LessonScope) -> Result<(usize, bool), StoreError> {
        let listed = self.rows(scope)?;
        let rows = listed.rows();
        // #968 p1/p2: the marker is the only durable sign a walk was cut — nothing resumes any more —
        // and the next COMPLETE walk clears it. Written here because this is where the cut is learnt.
        let root = self.fallback.root();
        if listed.is_complete() {
            clear_pull_marker(root, scope);
        } else {
            pull_incomplete_marker(root, scope, rows.len());
            jack_provider::debug::log(&format!(
                "#968: the read of `{}` did not reach the domain's end ({} rows): the sets kept are \
                 the front, and this scope is NOT pushed against it",
                scope.lesson_domain(),
                rows.len()
            ));
        }
        let mut local = self.fallback.generations(scope)?;
        let mut pulled = 0usize;
        for theirs in Self::generations_in(rows)? {
            if local.iter().any(|mine| Self::same_set(mine, &theirs)) {
                continue;
            }
            // #964 M2: a set longer than the domain allows is cut to the domain's limit, with a log
            // line — the file's append REFUSES an over-long set, and a refusal here would take the
            // whole pull (and every later one) down on a single foreign row. The leading lessons are
            // kept: `stored_rank` is rank order, so the tail is what a rewrite would have dropped.
            let mut lessons = theirs.lessons.clone();
            if lessons.len() > JACK_LESSONS_PER_SET {
                jack_provider::debug::log(&format!(
                    "#957: node set {} for `{}` holds {} lessons; {JACK_LESSONS_PER_SET} kept, {} skipped",
                    theirs.gen,
                    scope.lesson_domain(),
                    lessons.len(),
                    lessons.len() - JACK_LESSONS_PER_SET
                ));
                lessons.truncate(JACK_LESSONS_PER_SET);
            }
            // The file's own append keeps the file's numbering honest and mints its ids. The cap is
            // the real per-set cap: `0` would refuse every non-empty set, since `Generation::new`
            // compares the set against it.
            let mine = self.fallback.append_generation(
                scope,
                lessons,
                theirs.from_failure.clone(),
                JACK_LESSONS_PER_SET,
            )?;
            let trial = Self::trial_in(rows, theirs.gen);
            if trial != Trial::default() {
                self.fallback.put_trial(scope, mine.gen, trial)?;
            }
            let (status, paired) = Self::status_in(rows, theirs.gen)?;
            if status != GenerationStatus::Candidate || paired.is_some() {
                self.fallback.put_status(scope, mine.gen, status, paired)?;
            }
            pulled += 1;
            jack_provider::debug::log(&format!(
                "#957: pulled generation {} from the node for `{}` as {}",
                theirs.gen,
                scope.lesson_domain(),
                mine.gen
            ));
            local.push(mine);
        }
        // The pointer follows the sets: a node pointer the file does not name is adopted, so the
        // pulled set becomes live here too. The file's own pointer wins when it already has one.
        if self.fallback.pointer(scope)?.is_none() {
            if let Some(mut pointer) = Self::pointer_in(rows)? {
                let stored = self.fallback.generations(scope)?;
                let have = |gen: u64| stored.iter().any(|stored| stored.gen == gen);
                // #964 M1: `best` is validated like `live`, not just carried along. The file
                // store's `put_pointer` checks BOTH and answers `MissingGeneration`, and `sync_scope`
                // only logs a pull error — so a node pointer naming a `best` no set backs (another
                // agent's, or one that never migrated) made every start's pull fail at this last
                // step, forever. `best` is recorded, never followed, so clamping it to `live` loses
                // nothing and keeps the pointer adoptable for the `live` it does back.
                if have(pointer.live) {
                    if !have(pointer.best) {
                        pointer.best = pointer.live;
                    }
                    self.fallback.put_pointer(&pointer)?;
                }
            }
        }
        Ok((pulled, listed.is_complete()))
    }

    /// Every row in `scope`'s node domain, parsed, paired with the node's `memory_id`, plus whether
    /// the read reached the domain's end, as a CASE (#968 M2).
    fn rows_with_ids(
        &self,
        scope: &LessonScope,
    ) -> Result<DomainRows<Vec<(String, Value)>>, StoreError> {
        let (rows, complete) = self.node.list_memories(&scope.lesson_domain())?;
        let mut values = Vec::with_capacity(rows.len());
        for (memory_id, content) in rows {
            // #964 M2: a row that is not JSON skips THAT ROW, with a log line — not the whole scope.
            // The domain is shared, so one foreign or half-written row used to fail the pull (and
            // with it the push) for the entire scope, on every start. The `memory_id` is logged so
            // the row can be found.
            match serde_json::from_str(&content) {
                Ok(value) => values.push((memory_id, value)),
                Err(err) => jack_provider::debug::log(&format!(
                    "#957: the node row {memory_id} in `{}` is not JSON ({err}); row skipped",
                    scope.lesson_domain()
                )),
            }
        }
        Ok(DomainRows::of(values, complete))
    }

    /// Every record in `scope`'s node domain, parsed, plus whether the read was complete.
    fn rows(&self, scope: &LessonScope) -> Result<DomainRows<Vec<Value>>, StoreError> {
        let listed = self.rows_with_ids(scope)?;
        let complete = listed.is_complete();
        let values = listed
            .into_rows()
            .into_iter()
            .map(|(_memory_id, value)| value)
            .collect();
        // The case is re-made from the one word that survived: a cut stays cut through the map, so no
        // caller can read a front slice as the whole domain.
        Ok(DomainRows::of(values, complete))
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
    ///
    /// #964 L6: `push_scope` now parses its one listing in place, so this is the other callers' and
    /// the rows' helper rather than the push's own listing.
    #[cfg_attr(not(test), allow(dead_code))]
    fn node_generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
        Self::generations_in(self.rows(scope)?.rows())
    }

    /// The last pointer written on the node, if any.
    fn node_pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
        Self::pointer_in(self.rows(scope)?.rows())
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

    /// A node record with `fields` spread onto it — FLAT, which is what [`Self::trial_in`] and
    /// [`Self::status_in`] fold. The file store nests a trial under `"trial"` and reads it back
    /// that way, so its own append cannot be reused for a node row.
    fn flat_row(record: &str, gen: u64, fields: &Value) -> Value {
        let mut row = json!({ "record": record, "gen": gen });
        if let (Some(object), Some(fields)) = (row.as_object_mut(), fields.as_object()) {
            object.extend(fields.clone());
        }
        row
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

    /// Write each lesson as its own node memory, take the node's real `memory_id` as the lesson's
    /// id, then write the whole generation record carrying those ids. Returns the stored
    /// generation so the caller and the file mirror both see the id-bearing record.
    ///
    /// #428: a lesson row an earlier attempt already wrote is adopted with its existing
    /// `memory_id` instead of being uploaded again — the only completion witness is the generation
    /// record, so a failure between the lesson rows and the record leaves the rows behind, and
    /// re-uploading them would accumulate a second copy of every lesson in the domain (and count
    /// against the node's non-paginated `GET /v1/memory/list` cap).
    /// The store-error KIND as one word, so a log line names it without the payload (#957).
    fn kind_of(err: &StoreError) -> &'static str {
        match err {
            StoreError::Io(_) => "io",
            StoreError::NumberTaken { .. } => "number-taken",
            StoreError::Malformed(_) => "malformed",
            StoreError::Stale { .. } => "stale",
            StoreError::MissingGeneration { .. } => "missing-generation",
            StoreError::TooManyLessons { .. } => "too-many-lessons",
            StoreError::SeedWithoutPointer { .. } => "seed-without-pointer",
        }
    }

    /// #957: log a failed node step with its KIND, the STEP it failed at and the MILLISECONDS it
    /// took, then hand the error back. Without the kind a `NumberTaken` and a timeout read alike;
    /// without the step the line says a write failed but not which of list, lesson n of m, record or
    /// pointer; without the time the second cause of #957 (a node that confirms later than the wait)
    /// is invisible again.
    fn step_failed<T>(
        step: &str,
        domain: &str,
        started: std::time::Instant,
        err: StoreError,
    ) -> Result<T, StoreError> {
        jack_provider::debug::log(&format!(
            "#957: node step `{step}` for `{domain}` failed after {} ms: kind={} ({err})",
            started.elapsed().as_millis(),
            Self::kind_of(&err)
        ));
        Err(err)
    }

    fn write_generation_to_node(
        &self,
        scope: &LessonScope,
        generation: &Generation,
    ) -> Result<Generation, StoreError> {
        let started = std::time::Instant::now();
        let existing = match self.rows_with_ids(scope) {
            Ok(listed) => listed.into_rows(),
            Err(err) => {
                return Self::step_failed("list", &scope.lesson_domain(), started, err);
            }
        };
        self.write_generation_with(scope, generation, &existing)
    }

    /// The same write off rows the caller has ALREADY read (#964 L6: one listing per pass).
    ///
    /// `existing` is used only to recognise lesson rows an earlier, failed attempt of this same set
    /// already wrote (#428), so it may be the listing taken before this pass copied anything.
    fn write_generation_with(
        &self,
        scope: &LessonScope,
        generation: &Generation,
        existing: &[(String, Value)],
    ) -> Result<Generation, StoreError> {
        let domain = scope.lesson_domain();
        let started = std::time::Instant::now();
        let mut lessons = Vec::with_capacity(generation.lessons.len());
        let total = generation.lessons.len();
        for (position, lesson) in generation.lessons.iter().enumerate() {
            let memory_id = match existing.iter().find(|(_id, value)| {
                Self::is_own_lesson_row(value, generation.gen, position, lesson)
            }) {
                Some((id, _value)) => id.clone(),
                None => {
                    let step = format!("lesson {} of {}", position + 1, total);
                    match self.node.write_memory(
                        &domain,
                        &lesson_to_value(lesson, generation.gen, position).to_string(),
                    ) {
                        Ok(id) => id,
                        Err(err) => return Self::step_failed(&step, &domain, started, err),
                    }
                }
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
        match self
            .node
            .write_memory(&domain, &stored.to_value().to_string())
        {
            Ok(_) => Ok(stored),
            Err(err) => Self::step_failed("record", &domain, started, err),
        }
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
            // Straight to the NODE: the file already holds this trial, it is the node that is being
            // brought up to the file, and `put_trial` would write the file back to itself (#957).
            self.write_record(
                scope,
                &Self::flat_row("trial", generation.gen, &trial.to_value()),
            )?;
            wrote = true;
        }
        let status = self.fallback.status_of(scope, generation.gen)?;
        let paired = self.fallback.paired_of(scope, generation.gen)?;
        let (node_status, node_paired) = Self::status_in(node_rows, generation.gen)?;
        let has_carry = status != GenerationStatus::Candidate || paired.is_some();
        let node_is_empty = node_status == GenerationStatus::Candidate && node_paired.is_none();
        if has_carry && node_is_empty {
            let mut fields = json!({ "status": status.as_str() });
            if let (Some(object), Some(paired)) = (fields.as_object_mut(), paired) {
                object.insert("paired".to_string(), paired.to_value());
            }
            self.write_record(scope, &Self::flat_row("status", generation.gen, &fields))?;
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
        let listed = self.rows(scope)?;
        // #968 M2: an incomplete list never leads to an upload. A front slice hides the sets behind
        // the cut, so "the node lacks this generation" is unanswerable off it — writing now is the
        // very growth #964 fc24 removed. The next start reads whole and the migration finishes then.
        if !listed.is_complete() {
            jack_provider::debug::log(&format!(
                "#968: the migration of `{}` waits: the node read did not reach the domain's end",
                scope.lesson_domain()
            ));
            return Ok(0);
        }
        let node_rows = listed.into_rows();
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
                    let stored = self.write_generation_to_node(scope, generation)?;
                    // The node minted the ids: amend them into the file's line, which minted `l<n>`
                    // ones, so the store that is read names the ids the node holds (#957).
                    self.fallback.amend_generation(scope, &stored)?;
                    // Trials and statuses are carried too, so a migrated generation keeps its
                    // score.
                    let rows = self.rows(scope)?.into_rows();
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

    /// #968 H1: what a `sync_scope` did, so a caller cannot mistake "no error" for "pushed".
    ///
    /// A cut read skips the push on purpose, so `Pushed` is the only answer that means the node holds
    /// the file's sets. `Skipped` is the one the owed marker exists for, and it must survive the frame.
    ///
    /// #968 M3, the hold does NOT fail open. Nothing resumes the walk, so every start re-reads from 0
    /// and meets the same `LESSON_LIST_PAGES` budget the same way. A domain permanently longer than
    /// one page therefore skips its push for the life of the machine: not silently (the debug line
    /// below fires and vitals warns on the `.pull` marker), but with no backoff and no "push anyway
    /// after N cut starts" — the only exit is the domain shrinking under the cut. Observed domains are
    /// ~200 rows against a 200-row page, so this is the arm with no exit rather than today's default.
    fn sync_scope(&self, scope: &LessonScope, pull: bool) -> Result<SyncOutcome, StoreError> {
        if pull {
            // A failed pull is logged and the push still runs: a node that cannot be read now must
            // not stop a write being copied, and the next start pulls again.
            match self.pull_scope(scope) {
                Ok((_pulled, true)) => {}
                // #968 p1: a CUT read is a front slice, and a push against it cannot see the sets
                // behind the cut — so it would write sets the node already holds, which is the growth
                // #964 fc24 removed. The copy waits for a start whose read reaches the end; the file
                // still holds everything, so nothing is lost by waiting.
                Ok((pulled, false)) => {
                    jack_provider::debug::log(&format!(
                        "#968: `{}`: {pulled} set(s) pulled from a cut read; the push is skipped \
                         and the next start tries again",
                        scope.lesson_domain()
                    ));
                    return Ok(SyncOutcome::Skipped);
                }
                Err(err) => {
                    // #968 sec p2: the marker outlived the hold it describes. A failed pull means
                    // this start cannot say the walk was cut, and the push below runs against the
                    // file — so a cut an earlier start marked holds nothing back any more, and a
                    // marker left standing reports a hold that is over. The next start reads again
                    // and re-marks it if the walk is still cut.
                    clear_pull_marker(self.fallback.root(), scope);
                    jack_provider::debug::log(&format!(
                        "#957: the pull of `{}` failed ({err}); the session runs on the file alone",
                        scope.lesson_domain()
                    ));
                }
            }
        }
        self.push_scope(scope)?;
        Ok(SyncOutcome::Pushed)
    }
}

impl LessonStorage for NodeLessonStore {
    /// #957: the FILE, and only the file — one read, no network, whatever the node is doing. The
    /// node is a copy kept current by the background pass, so it is never consulted here.
    fn generations(&self, scope: &LessonScope) -> Result<Vec<Generation>, StoreError> {
        self.fallback.generations(scope)
    }

    fn pointer(&self, scope: &LessonScope) -> Result<Option<LessonPointer>, StoreError> {
        self.fallback.pointer(scope)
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
        // #957: the file holds the set and decides the numbers; the background push copies it. The
        // duplicate check is the file's own (`NumberTaken`), so it is exact for the store that is
        // read, and a node that is unreachable cannot turn a write into a failure.
        self.fallback.put_generation(scope, generation)?;
        self.enqueue_push(scope);
        Ok(())
    }

    fn put_pointer(&self, pointer: &LessonPointer) -> Result<(), StoreError> {
        let scope = &pointer.scope;
        let generations = self.generations(scope)?;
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
        // #957: the pointer goes to the file, beside the set it names, in one place. The background
        // push publishes the pair on the node; nothing in the turn waits for that.
        self.fallback.put_pointer(pointer)
    }

    fn commit_pointer(
        &self,
        pointer: &LessonPointer,
        expected_live: Option<u64>,
    ) -> Result<(), StoreError> {
        let scope = &pointer.scope;
        // #957: the file is the only store read, so the compare-and-set compares against it.
        let current = self.fallback.pointer(scope)?;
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

    /// #957: append, file first.
    ///
    /// The node is a whole network round trip and, since #957, can confirm later than any wait worth
    /// putting at the end of a session. So the set is written to the file store FIRST — no network,
    /// milliseconds, complete — and that counts as stored. The node copy is the tail of the write and
    /// runs in the background; an interrupted copy is pending and the next start's migration repeats
    /// it, so nothing is lost and nothing is sent twice.
    ///
    /// Every kind of node error falls back, not only [`StoreError::Io`]: `NumberTaken`, `Malformed`,
    /// `Stale` and `MissingGeneration` used to escape a store that had a healthy file beside it, and
    /// a half-written generation (a lesson row without its record) made `NumberTaken` recur for
    /// ever. With the file owning the write, the node can fail in any way at all.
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
        // The file store is the writer now; the number it picks is the generation number.
        let started = std::time::Instant::now();
        let stored = match self
            .fallback
            .append_generation(scope, lessons, from_failure, cap)
        {
            Ok(stored) => {
                // The file is the store, so a landed write is the fault gone (#957 vitals).
                let _ = std::fs::remove_file(
                    health_dir(self.fallback.root()).join(format!("{}.fault", marker_name(scope))),
                );
                stored
            }
            Err(err) => {
                // A failed write to the FILE is the one fault that loses something outright, and it
                // is the store a session reads — so it is recorded durably, not only logged (#957).
                file_fault_marker(self.fallback.root(), scope, &err.to_string());
                jack_provider::debug::log(&format!(
                    "#957: the file write for `{}` FAILED ({err}); the set is not stored",
                    scope.lesson_domain()
                ));
                return Err(err);
            }
        };
        jack_provider::debug::log(&format!(
            "#957: generation {} for `{}` is stored in the file ({} ms, {} lessons); the SAGE copy \
             follows in the background",
            stored.gen,
            scope.lesson_domain(),
            started.elapsed().as_millis(),
            stored.lessons.len()
        ));
        self.enqueue_push(scope);
        Ok(stored)
    }

    fn trial_of(&self, scope: &LessonScope, gen: u64) -> Result<Trial, StoreError> {
        self.fallback.trial_of(scope, gen)
    }

    fn put_trial(&self, scope: &LessonScope, gen: u64, trial: Trial) -> Result<(), StoreError> {
        let existing = self.generations(scope)?;
        if !existing.iter().any(|stored| stored.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        self.fallback.put_trial(scope, gen, trial)?;
        self.enqueue_push(scope);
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
        let existing = self.generations(scope)?;
        if !existing.iter().any(|stored| stored.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        let current = self.trial_of(scope, gen)?;
        let next = Trial {
            successes: current.successes.saturating_add(successes),
            tasks: current.tasks.saturating_add(tasks),
            matched_tasks: current.matched_tasks.saturating_add(matched_tasks),
        };
        self.fallback.put_trial(scope, gen, next)?;
        self.enqueue_push(scope);
        Ok(next)
    }
    fn status_of(&self, scope: &LessonScope, gen: u64) -> Result<GenerationStatus, StoreError> {
        self.fallback.status_of(scope, gen)
    }

    fn paired_of(
        &self,
        scope: &LessonScope,
        gen: u64,
    ) -> Result<Option<PairedOutcome>, StoreError> {
        self.fallback.paired_of(scope, gen)
    }

    fn put_status(
        &self,
        scope: &LessonScope,
        gen: u64,
        status: GenerationStatus,
        paired: Option<PairedOutcome>,
    ) -> Result<(), StoreError> {
        let existing = self.generations(scope)?;
        if !existing.iter().any(|stored| stored.gen == gen) {
            return Err(StoreError::MissingGeneration {
                scope: scope.lesson_domain(),
                gen,
            });
        }
        self.fallback.put_status(scope, gen, status, paired)?;
        self.enqueue_push(scope);
        Ok(())
    }

    /// #957 point 4(a): append one failure record for a failed turn.
    ///
    /// A failure record names no generation, so — unlike `put_status` — there is nothing to check
    /// against the stored sets and nothing here can make a turn's own failure write fail.
    ///
    /// #964 M6: no push is enqueued, because the push does not carry this log — `push_scope` writes
    /// lessons, the generation, trial and status only. The record stays in the file, which is the
    /// store; a peer lane reads its own file. The doc here used to promise a copy that never came.
    fn record_failure(
        &self,
        scope: &LessonScope,
        record: &FailureRecord,
    ) -> Result<(), StoreError> {
        self.fallback.record_failure(scope, record)
    }

    fn failures(&self, scope: &LessonScope) -> Result<Vec<FailureRecord>, StoreError> {
        self.fallback.failures(scope)
    }

    // #957 D: the counts ride the same fallback as the failure log — a note, local to the file, and
    // never worth a push to the node.
    fn record_count(&self, scope: &LessonScope, record: &CountRecord) -> Result<(), StoreError> {
        self.fallback.record_count(scope, record)
    }

    fn counts(&self, scope: &LessonScope) -> Result<Vec<CountRecord>, StoreError> {
        self.fallback.counts(scope)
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

    fn list_memories(&self, domain: &str) -> Result<(Vec<(String, String)>, bool), StoreError> {
        match self.surface.list_domain_memories(domain) {
            Some(Ok((rows, complete))) => Ok((rows, complete)),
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

    fn list_memories(&self, _domain: &str) -> Result<(Vec<(String, String)>, bool), StoreError> {
        // #957: the real route answers `sort=newest` under a LIMIT, so the OLDEST rows are what fall
        // past the cut — a stand-in that returned every row would hide exactly the defect the
        // 250-row row exists for. The response is then reversed back to oldest-first, as `wire.rs`
        // does, so insertion order stays the caller's reading order.
        let rows = self.rows();
        let cut = rows
            .len()
            .saturating_sub(jack_sage::LESSON_LIST_LIMIT as usize);
        // #968 p1: `cut > 0` is exactly a domain longer than one page, which is the incomplete case.
        Ok((rows.into_iter().skip(cut).collect(), cut == 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The log bound is asserted directly, and it has no non-test reader here.
    use jack_core::reasoning::FAILURE_KEEP;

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

    /// The same, over the node trait rather than one double, so a row can hand in whichever double
    /// it needs (the L6 row counts requests on `RecordingNode`).
    fn store_dyn(node: Arc<dyn LessonNode>, dir: &std::path::Path) -> NodeLessonStore {
        NodeLessonStore::new(node, Arc::new(LessonFileStore::open(dir.to_path_buf())))
    }

    fn store_flaky(node: Arc<FlakyNode>, dir: &std::path::Path) -> NodeLessonStore {
        NodeLessonStore::new(node, Arc::new(LessonFileStore::open(dir.to_path_buf())))
    }

    /// #957 RED: the live set must be FOUND in a domain of 250 rows.
    ///
    /// `GET /v1/memory/list` answers `sort=newest` under one LIMIT and has no continuation cursor, so
    /// the OLDEST rows are what fall past the cut: at the old limit of 200, a generation sitting at the
    /// head of a 250-row domain was never fetched and the pull silently lost it. The set here is put at
    /// the head and buried under filler rows, which is that domain exactly.
    #[test]
    fn the_pull_finds_a_live_set_in_a_domain_of_250_rows() {
        let node = Arc::new(MemoryLessonNode::new());
        let source = tempdir::TempDir::new("lessons-250-source").unwrap();
        let scope = scope();

        // The set is the OLDEST thing in the domain: written first, then pushed.
        let writer = store(Arc::clone(&node), source.path());
        writer
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        // The pointer is what the pull adopts; without it the node holds a set nothing names.
        writer
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        writer.flush_node_copy();
        // Buried far past the old 200-row cut, so only a limit that reaches 250 can see it.
        for n in 0..248 {
            node.write_memory(
                &scope.lesson_domain(),
                &format!("{{\"record\":\"filler\",\"n\":{n}}}"),
            )
            .unwrap();
        }
        assert_eq!(
            node.rows().len(),
            251,
            "one lesson, one generation, one pointer, 248 filler"
        );

        // A FRESH file pulls from a node that already holds the set, which is a second machine.
        let target = tempdir::TempDir::new("lessons-250-target").unwrap();
        let puller = store(Arc::clone(&node), target.path());
        puller.pull_scope(&scope).unwrap();

        let pulled = puller.generations(&scope).unwrap();
        assert_eq!(
            pulled.len(),
            1,
            "the set at the head of a 250-row domain must be pulled, got {pulled:?}"
        );
        assert_eq!(pulled[0].lessons.len(), 1);
        assert!(
            puller.pointer(&scope).unwrap().is_some(),
            "the pointer follows the set, so the pulled one becomes live here too"
        );
    }

    #[test]
    fn a_generation_round_trips_with_node_memory_ids() {
        let dir = tempdir::TempDir::new("lessons-node-roundtrip").unwrap();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        let scope = scope();

        // #957: what the append returns is the FILE's record, written with no network, so its ids are
        // the file's own. The node's ids arrive with the copy and are amended into the file.
        let stored = store
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        assert_eq!(stored.gen, 1);
        assert_eq!(stored.lessons.len(), 1);
        store.flush_node_copy();

        let read = store.generations(&scope).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].gen, stored.gen);
        assert!(
            read[0].lessons[0].id.starts_with("mem-"),
            "the lesson id must be the node memory id, got {}",
            read[0].lessons[0].id
        );
        // The file converged on the node's id: a file-ahead read must not hand out the file's `l0`.
        assert_eq!(
            store.fallback.generations(&scope).unwrap()[0].lessons[0].id,
            read[0].lessons[0].id,
            "the node's ids must be written back into the file"
        );
        let id = read[0].lessons[0].id.clone();
        assert!(
            node.rows().iter().any(|(row_id, content)| {
                row_id == &id && content.contains("\"record\":\"lesson\"")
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

        fn list_memories(&self, domain: &str) -> Result<(Vec<(String, String)>, bool), StoreError> {
            self.requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(("list", domain.to_string()));
            Ok((Vec::new(), true))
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
        // #957: the append returns the FILE's record and writes no network, so the node id arrives
        // with the copy. An outcome report names a node id, so it can only be sent once the copy has
        // run — that is the id the file is amended to as well.
        store.flush_node_copy();
        let id = store.generations(&scope).unwrap()[0].lessons[0].id.clone();
        assert!(
            id.starts_with("mem-"),
            "the id an outcome report names must be the node's, got {id} (file record {})",
            stored.lessons[0].id
        );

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

    /// A node whose WRITE blocks until the gate is opened, and which counts its list calls.
    ///
    /// It is the slow node the brief's timings are about: a copy that takes 40 s, or one that never
    /// finishes, must not be waited for by the turn.
    struct GatedNode {
        inner: MemoryLessonNode,
        open: Mutex<bool>,
        cv: std::sync::Condvar,
        lists: AtomicU64,
    }

    impl GatedNode {
        /// A node that never confirms: the gate starts shut and stays shut.
        fn never_confirms() -> Self {
            Self {
                inner: MemoryLessonNode::new(),
                open: Mutex::new(false),
                cv: std::sync::Condvar::new(),
                lists: AtomicU64::new(0),
            }
        }

        fn open_gate(&self) {
            *self
                .open
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            self.cv.notify_all();
        }
    }

    impl LessonNode for GatedNode {
        fn write_memory(&self, domain: &str, content: &str) -> Result<String, StoreError> {
            let mut open = self
                .open
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*open {
                open = self
                    .cv
                    .wait(open)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            drop(open);
            self.inner.write_memory(domain, content)
        }

        fn list_memories(&self, domain: &str) -> Result<(Vec<(String, String)>, bool), StoreError> {
            self.lists.fetch_add(1, Ordering::SeqCst);
            self.inner.list_memories(domain)
        }
    }

    fn store_gated(node: Arc<GatedNode>, dir: &std::path::Path) -> NodeLessonStore {
        NodeLessonStore::new(node, Arc::new(LessonFileStore::open(dir.to_path_buf())))
    }

    fn store_recording(node: Arc<RecordingNode>, dir: &std::path::Path) -> NodeLessonStore {
        NodeLessonStore::new(node, Arc::new(LessonFileStore::open(dir.to_path_buf())))
    }

    /// #957 RED, the brief's case (a): the NODE is ahead — another machine wrote there, or the file
    /// was restored from an older copy. The file's numbers alone give this append 4; the node already
    /// holds a DIFFERENT set under 4, so the copy found a 4, called it done and the new set was lost
    /// without a line in the log.
    #[test]
    fn a_set_appended_under_a_number_the_node_uses_for_another_set_is_kept() {
        let dir = tempdir::TempDir::new("lessons-node-ahead").unwrap();
        let scope = scope();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        // The node is ahead: numbers 1..8, and its 4 is a different set from anything local.
        for gen in 1..=8u64 {
            let set = if gen == 4 { second_lesson() } else { lesson() };
            let generation = Generation::new(gen, vec![set], None, 8).unwrap();
            store.write_generation_to_node(&scope, &generation).unwrap();
        }
        // The file is behind: three generations of its own, so its next number is 4.
        for _ in 0..3 {
            store
                .fallback
                .append_generation(&scope, vec![lesson()], None, 8)
                .unwrap();
        }
        let stored = store
            .append_generation(&scope, vec![lesson()], Some("the fifth".into()), 8)
            .unwrap();
        assert_eq!(stored.gen, 4, "the file numbers from the file alone");
        // Counted BEFORE the copy: the worker's first pass also pulls, which legitimately adds the
        // node's own sets to the file.
        assert_eq!(
            LessonFileStore::open(dir.path().to_path_buf())
                .generations(&scope)
                .unwrap()
                .len(),
            4,
            "nothing local is dropped either"
        );

        store.flush_node_copy();
        // After the copy the file legitimately also holds the node's own sets: the worker's first
        // pass pulls them. What must hold is that none of the four local ones was dropped.
        let local: Vec<u64> = LessonFileStore::open(dir.path().to_path_buf())
            .generations(&scope)
            .unwrap()
            .iter()
            .map(|generation| generation.gen)
            .collect();
        for gen in 1..=4u64 {
            assert!(
                local.contains(&gen),
                "local generation {gen} was dropped: {local:?}"
            );
        }
        // The pull runs at the start of a session; drive it directly so a failure names itself.
        store.pull_scope(&scope).unwrap();
        let on_node = NodeLessonStore::generations_in(&node_records(&node.rows())).unwrap();
        let kept = on_node
            .iter()
            .find(|generation| generation.from_failure.as_deref() == Some("the fifth"))
            .expect("the appended set must reach the node instead of being lost");
        assert_ne!(
            kept.gen, 4,
            "it must be written under a free number, never over the node's own 4"
        );
        let own = on_node
            .iter()
            .find(|generation| generation.gen == 4)
            .expect("the node's own 4 is still there");
        assert_eq!(
            own.lessons[0].cue,
            second_lesson().cue,
            "the node's set keeps its number and its content"
        );
    }

    /// #957 P1 RED: a start must not GROW the node. Numbers are not identity — the same set under
    /// another number is the same set, and a repeat start that compared by number re-uploaded it
    /// (six starts made six sets on the node from three local ones).
    ///
    /// The numbers replay the operator's own node: hers have gaps, so a file at 1,2 against a node
    /// at 1,2,8 was the tail again under 4,5,6,7,8.
    #[test]
    fn a_repeat_start_does_not_grow_the_node_with_copies_of_sets_it_has() {
        /// Six starts of one project, then the set count on the node.
        fn sets_after_six_starts(local_gens: &[u64], node_gens: &[u64]) -> (usize, usize) {
            let dir = tempdir::TempDir::new("lessons-sync-by-content").unwrap();
            let scope = scope();
            let node = Arc::new(MemoryLessonNode::new());
            let store = store(Arc::clone(&node), dir.path());
            // The node holds its sets; every one is `lesson()`, so the file's copies are the SAME
            // sets under other numbers — exactly what a replay produces.
            for gen in node_gens {
                let generation = Generation::new(*gen, vec![lesson()], None, 8).unwrap();
                store.write_generation_to_node(&scope, &generation).unwrap();
            }
            for gen in local_gens {
                store
                    .fallback
                    .put_generation(
                        &scope,
                        &Generation::new(*gen, vec![lesson()], None, 8).unwrap(),
                    )
                    .unwrap();
            }
            for _ in 0..6 {
                store.push_scope(&scope).unwrap();
            }
            let on_node_len = NodeLessonStore::generations_in(&node_records(&node.rows()))
                .unwrap()
                .len();
            let on_file_len = store.fallback.generations(&scope).unwrap().len();
            (on_node_len, on_file_len)
        }

        // Case 1: same number, other content could not be told apart, so 3..8 were written again.
        let (on_node, on_file) = sets_after_six_starts(&[1, 2, 3], &[1, 2, 3]);
        assert_eq!(
            (on_node, on_file),
            (3, 3),
            "six starts over three already-present sets must leave three, got node {on_node} file \
             {on_file}"
        );

        // Case 2: a number gap on the node. The file's 1..5 are all the same set the node ALREADY
        // holds under 1,2 — a gap is an addressing fact, not a reason to write the tail again. The
        // push does not pull, so the node's own 8 stays off the file and the FILE count does not move.
        let (on_node, on_file) = sets_after_six_starts(&[1, 2, 3, 4, 5], &[1, 2, 8]);
        assert_eq!(
            (on_node, on_file),
            (3, 5),
            "a gap on the node must not re-upload the tail the node already has, got node {on_node} \
             file {on_file}"
        );
    }

    /// #957 P2 RED: the pointer is ONE fact, so a push may not add a row for it when the node
    /// already says the same thing — every push wrote it, one more row each start, towards the very
    /// list limit P3 is about.
    ///
    /// It must still be written when it DIFFERS, and it must name the number the set has on the
    /// node, which is not always the file's own number.
    #[test]
    fn a_push_writes_the_pointer_only_when_it_differs() {
        let dir = tempdir::TempDir::new("lessons-pointer-once").unwrap();
        let scope = scope();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());
        store
            .fallback
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        store
            .fallback
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();

        let pointer_rows = |node: &MemoryLessonNode| {
            node_records(&node.rows())
                .iter()
                .filter(|value| record_of(value) == Some("pointer"))
                .count()
        };
        store.push_scope(&scope).unwrap();
        assert_eq!(pointer_rows(&node), 1, "the first push writes the pointer");
        for _ in 0..5 {
            store.push_scope(&scope).unwrap();
        }
        assert_eq!(
            pointer_rows(&node),
            1,
            "five more pushes over the same pointer must not add a row each"
        );

        // A pointer that DIFFERS is written, and on this node the set is 1, so it says 1.
        store
            .fallback
            .append_generation(&scope, vec![second_lesson()], None, 8)
            .unwrap();
        store
            .fallback
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 2,
                best: 2,
            })
            .unwrap();
        store.push_scope(&scope).unwrap();
        assert_eq!(pointer_rows(&node), 2, "a moved pointer is one new row");
        let last = node_records(&node.rows())
            .into_iter()
            .rfind(|value| record_of(value) == Some("pointer"))
            .expect("the moved pointer is on the node");
        assert_eq!(
            last.get("live").and_then(Value::as_u64),
            Some(2),
            "the pointer must name the number the set has THERE, got {last}"
        );
    }

    /// #964 H1 RED: a set whose `avoid` was flipped locally is NOT the node's older copy, and the push
    /// must leave the flip in the file while writing the flipped set to the node.
    ///
    /// The bug: `same_set` compared cue and instruction only, so a flipped set read as "already on the
    /// node" — the hit path amended the file's line from the NODE's lessons and reverted the flip in
    /// the one store that is read, and the node never saw the flip at all. This is the case that
    /// matters for PR 2, where a `prefer` becomes an `avoid`.
    #[test]
    fn a_locally_flipped_avoid_pushes_as_a_new_set_and_stays_in_the_file() {
        let dir = tempdir::TempDir::new("lessons-h1-flip").unwrap();
        let scope = scope();
        let node = Arc::new(MemoryLessonNode::new());
        let store = store(Arc::clone(&node), dir.path());

        store
            .fallback
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        store.push_scope(&scope).unwrap();
        let after_first = node
            .rows()
            .iter()
            .filter(|(_id, content)| content.contains("\"record\":\"generation\""))
            .count();
        assert_eq!(after_first, 1, "the first push copies the set");

        // Flip the verb locally: the same cue and instruction, a different thing to do.
        let mut flipped = store.fallback.generations(&scope).unwrap().remove(0);
        flipped.lessons[0].avoid = Some("narrow".into());
        flipped.lessons[0].prefer = None;
        store.fallback.amend_generation(&scope, &flipped).unwrap();

        store.push_scope(&scope).unwrap();

        let read = store.generations(&scope).unwrap();
        assert_eq!(
            read[0].lessons[0].avoid.as_deref(),
            Some("narrow"),
            "the file is the store: the flip must survive the push, got {:?}",
            read[0].lessons[0]
        );
        assert_eq!(
            read[0].lessons[0].prefer, None,
            "and the flipped-away prefer must not come back"
        );
        let node_sets: Vec<Value> = node_records(&node.rows())
            .into_iter()
            .filter(|value| record_of(value) == Some("generation"))
            .collect();
        assert!(
            node_sets.len() >= 2,
            "the flipped set is a NEW set on the node, not a hit on the unflipped one: {node_sets:?}"
        );
        assert!(
            node_sets
                .last()
                .is_some_and(|set| set.to_string().contains("\"avoid\":\"narrow\"")),
            "and a copy carrying the flip is on the node, got {node_sets:?}"
        );
    }

    /// #964 M1 RED: a node pointer whose `best` names no stored set must not make the pull fail.
    ///
    /// The file store's `put_pointer` checks BOTH fields, and `sync_scope` only LOGS a pull error — so
    /// one such pointer (another agent's `best`, or one that never migrated) cost the whole pull on
    /// every start, forever. `best` is recorded, never followed, so it is clamped to `live`.
    #[test]
    fn a_node_pointer_whose_best_names_nothing_still_gets_adopted() {
        let source = tempdir::TempDir::new("lessons-m1-source").unwrap();
        let scope = scope();
        let node = Arc::new(MemoryLessonNode::new());
        let writer = store(Arc::clone(&node), source.path());
        writer
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        writer.push_scope(&scope).unwrap();
        // Through the RAW node double, so the file store's own check cannot clamp it on the way out.
        node.write_memory(
            &scope.lesson_domain(),
            &json!({
                "record": "pointer",
                "scope": scope.to_value(),
                "live": 1,
                "best": 9,
            })
            .to_string(),
        )
        .unwrap();

        let target = tempdir::TempDir::new("lessons-m1-target").unwrap();
        let puller = store(Arc::clone(&node), target.path());
        puller
            .pull_scope(&scope)
            .expect("a pointer with an unbacked best must not fail the pull");
        let adopted = puller
            .pointer(&scope)
            .unwrap()
            .expect("the pointer is adopted for the live it does back");
        assert_eq!(adopted.live, 1);
        assert_eq!(adopted.best, 1, "best is clamped to live, got {adopted:?}");
    }

    /// #964 M2 RED: what comes FROM the node is bounded. A 300 KB instruction is cut at the mark, and
    /// one row that is not JSON skips THAT ROW rather than the scope.
    #[test]
    fn an_enormous_node_instruction_is_bounded_and_a_bad_row_only_skips_itself() {
        let source = tempdir::TempDir::new("lessons-m2-source").unwrap();
        let scope = scope();
        let node = Arc::new(MemoryLessonNode::new());
        let writer = store(Arc::clone(&node), source.path());
        let mut huge = lesson();
        huge.instruction = "x".repeat(300 * 1024);
        writer
            .append_generation(&scope, vec![huge], None, 8)
            .unwrap();
        writer
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        writer.push_scope(&scope).unwrap();
        // A row that is not JSON at all, in the same domain.
        node.write_memory(&scope.lesson_domain(), "not json at all")
            .unwrap();

        let target = tempdir::TempDir::new("lessons-m2-target").unwrap();
        let puller = store(Arc::clone(&node), target.path());
        puller
            .pull_scope(&scope)
            .expect("a non-JSON row skips its row, not the scope");
        let read = puller.generations(&scope).unwrap();
        assert_eq!(read.len(), 1, "the good set still arrived, got {read:?}");
        let instruction = &read[0].lessons[0].instruction;
        let chars = instruction.chars().count();
        assert!(
            chars
                <= jack_core::reasoning::LESSON_TEXT_CHARS
                    + jack_core::reasoning::LESSON_TEXT_CUT.len()
                    + 1,
            "300 KB must be cut, got {chars} chars"
        );
        assert!(
            instruction.ends_with(jack_core::reasoning::LESSON_TEXT_CUT),
            "the cut must be visible, got {:?}",
            &instruction[instruction.len().saturating_sub(10)..]
        );
    }

    /// #964 draw: a set is compared as the store would KEEP it, so a node set that has to be cut
    /// on the way in still equals its own copy.
    ///
    /// `pull_scope` compared the node's set UNCUT and then stored it cut, so a node set longer than
    /// the domain allows (or carrying a 300 KB instruction) never equalled the copy it had just
    /// produced: every start pulled it again and the FILE grew by one set per start, off a node that
    /// was not growing at all. The text bound is symmetric already (`lesson_from_value` cuts for
    /// file and node alike); the lesson CAP was applied on the store side only.
    #[test]
    fn an_over_long_node_set_does_not_grow_the_file_on_every_start() {
        /// Six starts of one project over `node_sets`, then the set count on both sides.
        fn counts_after_six_starts(over_long: bool, huge_text: bool) -> (usize, usize) {
            let source = tempdir::TempDir::new("lessons-draw-node").unwrap();
            let scope = scope();
            let node = Arc::new(MemoryLessonNode::new());
            let writer = store(Arc::clone(&node), source.path());
            // The node holds a set it can still be read back from: `cap + 1` lessons, and/or an
            // instruction far past the text bound.
            let mut lessons: Vec<Lesson> = (0..JACK_LESSONS_PER_SET + usize::from(over_long))
                .map(|at| Lesson {
                    stored_rank: at as u32,
                    ..lesson()
                })
                .collect();
            if huge_text {
                lessons[0].instruction = "x".repeat(300 * 1024);
            }
            writer
                .write_generation_to_node(
                    &scope,
                    &Generation::new(1, lessons, None, usize::MAX).unwrap(),
                )
                .unwrap();

            let target = tempdir::TempDir::new("lessons-draw-file").unwrap();
            let puller = store(Arc::clone(&node), target.path());
            // A start is the pull, then the push.
            for _ in 0..6 {
                puller.sync_scope(&scope, true).unwrap();
            }
            let on_node = NodeLessonStore::generations_in(&node_records(&node.rows()))
                .unwrap()
                .len();
            let on_file = puller.fallback.generations(&scope).unwrap().len();
            (on_node, on_file)
        }

        for over_long in [true, false] {
            for huge_text in [true, false] {
                let (on_node, on_file) = counts_after_six_starts(over_long, huge_text);
                assert_eq!(
                    (on_node, on_file),
                    (1, 1),
                    "over_long={over_long} huge_text={huge_text}: six starts over one set must \
                     leave one on each side, got node {on_node} file {on_file}"
                );
            }
        }
    }

    /// #964 L6 RED: ONE listing per push.
    #[test]
    fn a_push_lists_the_domain_once() {
        let dir = tempdir::TempDir::new("lessons-l6-one-list").unwrap();
        let scope = scope();
        let node = Arc::new(RecordingNode::default());
        let store = store_dyn(Arc::clone(&node) as Arc<dyn LessonNode>, dir.path());
        store
            .fallback
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        store
            .fallback
            .put_pointer(&LessonPointer {
                scope: scope.clone(),
                live: 1,
                best: 1,
            })
            .unwrap();
        store.push_scope(&scope).unwrap();
        let lists = node
            .requests()
            .iter()
            .filter(|(kind, _)| *kind == "list")
            .count();
        assert_eq!(lists, 1, "the pass must read the domain once, got {lists}");
    }

    /// #964 L1 RED: the `.owed` stamp is written through a temp file and a rename, so a concurrent
    /// reader never sees an empty or half-written stamp. And the marker is REPLACED whole, not grown.
    #[test]
    fn the_owed_stamp_is_replaced_whole_and_leaves_no_temp_behind() {
        let dir = tempdir::TempDir::new("lessons-l1-atomic").unwrap();
        let scope = scope();
        pending_marker(dir.path(), &scope);
        // An old, LONGER stamp: should be replaced whole, not partly overwritten.
        let path = health_dir(dir.path()).join(format!("{}.owed", marker_name(&scope)));
        std::fs::write(&path, "1234567890123456789").unwrap();
        pending_marker(dir.path(), &scope);

        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            body.parse::<u64>().is_ok(),
            "the stamp must read back whole, got {body:?}"
        );
        assert!(
            body.len() < 19,
            "the longer old stamp must not survive around the new one, got {body:?}"
        );
        let temps: Vec<String> = std::fs::read_dir(health_dir(dir.path()))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(temps.is_empty(), "no temp file may be left, got {temps:?}");
    }

    /// #964 L3 RED: `file_faults` reads regular files only, and an empty one renders a reason.
    #[test]
    fn a_fault_directory_is_skipped_and_an_empty_fault_renders_a_reason() {
        let dir = tempdir::TempDir::new("lessons-l3-faults").unwrap();
        let health = health_dir(dir.path());
        std::fs::create_dir_all(health.join("a-dir.fault")).unwrap();
        std::fs::write(health.join("b-empty.fault"), "").unwrap();
        std::fs::write(health.join("c-real.fault"), "disk full\n").unwrap();

        let faults = file_faults(dir.path());
        assert_eq!(
            faults.len(),
            2,
            "the directory must be skipped and both files kept, got {faults:?}"
        );
        assert_eq!(faults[0].1, "write failed (no reason recorded)");
        assert_eq!(faults[1].1, "disk full");
    }

    /// #964 fc33 p3 RED: the health tree is owner only — `0700` folders, `0600` markers.
    ///
    /// These markers sat in a `0755` folder as `0644` files while the scope files they report on
    /// were already private, so a `.fault` quoting a path and an `.owed` naming a scope were
    /// world-readable. Both the marker and its temp sibling are checked, because the temp is what a
    /// concurrent reader can see before the rename.
    #[cfg(unix)]
    #[test]
    fn the_health_tree_and_its_markers_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempdir::TempDir::new("lessons-marker-modes").unwrap();
        let scope = scope();
        pending_marker(dir.path(), &scope);
        file_fault_marker(dir.path(), &scope, "disk full");

        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode(&health_dir(dir.path())),
            0o700,
            "the health folder must be owner only"
        );
        let owed = health_dir(dir.path()).join(format!("{}.owed", marker_name(&scope)));
        let fault = health_dir(dir.path()).join(format!("{}.fault", marker_name(&scope)));
        assert_eq!(mode(&owed), 0o600, "the owed marker must be owner only");
        assert_eq!(mode(&fault), 0o600, "the fault marker must be owner only");
    }

    /// #964 fc33 p5 RED: the failure log is decoded only where it is ASKED for.
    ///
    /// It used to be collected by every `read_scope`, so each `generations`, `pointer` and `put_*`
    /// cloned every log line and re-drained the tail for a log almost none of them wanted. The
    /// `StoredScope` no longer carries the lines at all; this row pins that a scope holding a full
    /// log still answers a generation read with the log left alone, and that `failures` is the one
    /// door to it, bounded at the NEWEST [`FAILURE_KEEP`].
    #[test]
    fn the_failure_log_is_read_only_where_it_is_asked_for() {
        let dir = tempdir::TempDir::new("lessons-log-lazy").unwrap();
        let scope = scope();
        let store = LessonFileStore::open(dir.path().to_path_buf());
        store
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        for at in 0..(FAILURE_KEEP + 5) {
            store
                .record_failure(
                    &scope,
                    &FailureRecord {
                        kind: "permission".into(),
                        key: "bash/guard-refused/note".into(),
                        situation: "blocked".into(),
                        outcome: "stuck".into(),
                        result: format!("step {at}"),
                        at: at as u64,
                    },
                )
                .unwrap();
        }

        // The generation read is unaffected by a log five deep past the bound.
        assert_eq!(store.generations(&scope).unwrap().len(), 1);

        let failures = store.failures(&scope).unwrap();
        assert_eq!(
            failures.len(),
            FAILURE_KEEP,
            "the log must be bounded at the newest {FAILURE_KEEP}"
        );
        assert_eq!(
            failures.last().unwrap().result,
            format!("step {}", FAILURE_KEEP + 4),
            "the NEWEST record is the one kept at the tail"
        );
    }

    /// #957 RED: a node that confirms only after 40 s must not hold the turn. The append is the file
    /// write — milliseconds — and a SECOND append while the first copy is still out must not wait
    /// for it either.
    ///
    /// #953: decided by ORDER, not by the clock. A `100 ms` budget flaked on a loaded shared runner
    /// ("the second append waited 151.994208ms"), and the clock is the wrong witness anyway: the gate
    /// never opens by itself, so a real wait would never end — it would hang rather than be late. So
    /// each append runs in its own thread and the test waits for the RESULT with a generous 30 s
    /// limit, which is a failure on a wait and no flake on a slow machine.
    #[test]
    fn an_append_returns_at_once_while_the_node_copy_is_still_out() {
        let dir = tempdir::TempDir::new("lessons-slow-node").unwrap();
        let scope = scope();
        let node = Arc::new(GatedNode::never_confirms());
        let store = Arc::new(store_gated(Arc::clone(&node), dir.path()));

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let appender = {
            let store = Arc::clone(&store);
            let scope = scope.clone();
            let done = done_tx.clone();
            std::thread::spawn(move || {
                store
                    .append_generation(&scope, vec![lesson()], None, 8)
                    .unwrap();
                done.send(()).unwrap();
            })
        };
        done_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the first append must return while the node is still confirming");
        appender.join().unwrap();
        assert!(
            node.inner.rows().is_empty(),
            "the node copy must still be OUT when the first append has already returned"
        );

        // The second append, with that copy still out, must not wait for it either.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let appender = {
            let store = Arc::clone(&store);
            let scope = scope.clone();
            std::thread::spawn(move || {
                store
                    .append_generation(&scope, vec![second_lesson()], None, 8)
                    .unwrap();
                done_tx.send(()).unwrap();
            })
        };
        done_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the second append must not wait for the first copy");
        appender.join().unwrap();

        // The node never answered and both sets are safe in the file — that is the whole point.
        assert_eq!(
            LessonFileStore::open(dir.path().to_path_buf())
                .generations(&scope)
                .unwrap()
                .len(),
            2
        );
        node.open_gate();
    }

    /// #957 RED, the brief's "killed after the file and before the node": the session dies with the
    /// copy still owed. The next start must push what the file holds, and push it ONCE.
    #[test]
    fn a_session_killed_before_the_copy_leaves_it_for_the_next_start() {
        let dir = tempdir::TempDir::new("lessons-killed-before-copy").unwrap();
        let scope = scope();
        // The first session's node refuses every write, so nothing of it lands (the kill).
        let dead = Arc::new(FlakyNode::new(1));
        {
            let first = store_flaky(Arc::clone(&dead), dir.path());
            first
                .append_generation(&scope, vec![lesson()], Some("before the kill".into()), 8)
                .unwrap();
            first.flush_node_copy();
        }
        assert!(
            dead.inner.rows().is_empty(),
            "an interrupted copy lands nothing"
        );

        // The next start: a healthy node, and the copy the file still owes.
        let node = Arc::new(MemoryLessonNode::new());
        let second = store(Arc::clone(&node), dir.path());
        second.enqueue_push(&scope);
        second.flush_node_copy();

        let rows = node.rows();
        let sets = node_records(&rows)
            .iter()
            .filter(|value| record_of(value) == Some("generation"))
            .count();
        assert_eq!(sets, 1, "the owed copy runs exactly once; rows: {rows:?}");
        assert_eq!(
            node_records(&rows)
                .iter()
                .filter(|value| record_of(value) == Some("lesson"))
                .count(),
            1,
            "the lesson is not sent twice either"
        );
        // And the failure the set carries survives the trip.
        let on_node = NodeLessonStore::generations_in(&node_records(&rows)).unwrap();
        assert_eq!(on_node[0].from_failure.as_deref(), Some("before the kill"));
    }

    /// #957 RED, the brief's "two sessions of one project append at once": both writes must land,
    /// under two DIFFERENT numbers.
    #[test]
    fn two_sessions_appending_at_once_take_two_numbers() {
        let dir = tempdir::TempDir::new("lessons-two-sessions").unwrap();
        let scope = scope();
        let left = Arc::new(store(Arc::new(MemoryLessonNode::new()), dir.path()));
        let right = Arc::new(store(Arc::new(MemoryLessonNode::new()), dir.path()));

        let (a, b) = (Arc::clone(&left), Arc::clone(&right));
        let (sc, sl) = (scope.clone(), lesson());
        let first =
            std::thread::spawn(move || a.append_generation(&sc, vec![sl], None, 8).unwrap().gen);
        let (sc2, sl2) = (scope.clone(), second_lesson());
        let second =
            std::thread::spawn(move || b.append_generation(&sc2, vec![sl2], None, 8).unwrap().gen);
        let (one, two) = (first.join().unwrap(), second.join().unwrap());

        assert_ne!(one, two, "two sessions must not take the same number");
        let kept = LessonFileStore::open(dir.path().to_path_buf())
            .generations(&scope)
            .unwrap();
        assert_eq!(kept.len(), 2, "both sets are complete in the file");
        assert!(kept.iter().all(|generation| generation.lessons.len() == 1));
    }

    /// #957 RED, the brief's "no node call during 100 consults": reading is the FILE only. The node
    /// is a copy, so a consult must make no request at all — the count is measured, not assumed.
    #[test]
    fn a_hundred_consults_make_no_node_request() {
        let dir = tempdir::TempDir::new("lessons-no-consult-read").unwrap();
        let scope = scope();
        let node = Arc::new(RecordingNode::default());
        let store = store_recording(Arc::clone(&node), dir.path());
        store
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        store.flush_node_copy();

        for _ in 0..100 {
            let _ = store.generations(&scope).unwrap();
            let _ = store.pointer(&scope).unwrap();
        }
        let lists = node
            .requests()
            .iter()
            .filter(|(kind, _)| *kind == "list")
            .count();
        let after_writes = lists;
        for _ in 0..100 {
            let _ = store.generations(&scope).unwrap();
        }
        assert_eq!(
            node.requests()
                .iter()
                .filter(|(kind, _)| *kind == "list")
                .count(),
            after_writes,
            "a consult reads the file; only the copy may talk to the node"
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

        fn list_memories(&self, domain: &str) -> Result<(Vec<(String, String)>, bool), StoreError> {
            self.inner.list_memories(domain)
        }
    }

    /// #957 2b: a node whose FIRST list fails and whose write then works — the shape of a failed
    /// pull followed by a push that still runs. `FlakyNode` cannot stand in: it fails a write by
    /// index and never fails a read, which is the half this distinction needs. Only the first list
    /// fails because the push re-lists the domain, and a node asleep for both would prove nothing
    /// about the push.
    struct DeafNode {
        inner: MemoryLessonNode,
        lists: AtomicU64,
    }

    impl DeafNode {
        fn new() -> Self {
            Self {
                inner: MemoryLessonNode::new(),
                lists: AtomicU64::new(0),
            }
        }

        fn rows(&self) -> Vec<(String, String)> {
            self.inner.rows()
        }
    }

    impl LessonNode for DeafNode {
        fn write_memory(&self, domain: &str, content: &str) -> Result<String, StoreError> {
            self.inner.write_memory(domain, content)
        }

        fn list_memories(&self, domain: &str) -> Result<(Vec<(String, String)>, bool), StoreError> {
            if self.lists.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(StoreError::Io("503 node asleep (simulated)".into()));
            }
            self.inner.list_memories(domain)
        }
    }

    /// #957 RED: the field defect. A node that REFUSES the write (`domain_claim_restricted`, a
    /// permanent 403) lost the lesson outright: `append_generation` fell back on the *read* only,
    /// the write error escaped, and the generation reached neither store (`write=store-failed`).
    /// The fallback is already there for reads, so the write must use it too.
    #[test]
    fn a_refused_node_write_keeps_the_lesson_in_the_file_store() {
        let dir = tempdir::TempDir::new("lessons-node-refused-write").unwrap();
        let scope = scope();
        let node = Arc::new(FlakyNode::new(1));
        let store = store_flaky(Arc::clone(&node), dir.path());
        let generation = store
            .append_generation(&scope, vec![lesson()], Some("a 403".into()), 8)
            .expect("a refused write must not lose the lesson while a file store is open");
        assert_eq!(generation.gen, 1);
        assert!(
            node.inner.rows().is_empty(),
            "the node refused, so it may hold nothing: {:?}",
            node.inner.rows()
        );
        let file_side = LessonFileStore::open(dir.path().to_path_buf());
        let kept = file_side.generations(&scope).unwrap();
        assert_eq!(
            kept.len(),
            1,
            "the generation must survive in the file store"
        );
        assert_eq!(kept[0].lessons[0].id, "l0");
        assert_eq!(
            kept[0].from_failure.as_deref(),
            Some("a 403"),
            "the failure the memory recorded must survive the fallback too"
        );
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
        // #957: two pointers, two owners. The FILE pointer is the resume target and still names
        // generation 2 — the file holds both sets, so walking it back to 1 would make the resumed run
        // re-migrate 2. The NODE pointer may only name what the node actually holds, so it names 1;
        // that is the #397 guarantee, kept.
        assert_eq!(
            pointer.live, 2,
            "the file pointer is the resume target and still names the generation the file holds"
        );
        let on_node = store
            .node_pointer(&scope)
            .unwrap()
            .expect("a partial migration must still publish a node pointer for what committed");
        assert_eq!(
            on_node.live, 1,
            "the node pointer may only name the generation the node holds"
        );
        assert_eq!(store.node_generations(&scope).unwrap().len(), 1);
        assert_eq!(store.generations(&scope).unwrap().len(), 2);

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

    /// A node holding nothing but filler rows, more than one page of them, so its listing is CUT.
    fn cut_node(scope: &LessonScope) -> Arc<MemoryLessonNode> {
        let node = Arc::new(MemoryLessonNode::new());
        for n in 0..(jack_sage::LESSON_LIST_LIMIT + 5) {
            node.write_memory(
                &scope.lesson_domain(),
                &format!("{{\"record\":\"filler\",\"n\":{n}}}"),
            )
            .unwrap();
        }
        node
    }

    /// #968 LOW: a marker whose scope file has been gone a while is dropped, so vitals stops warning
    /// about a scope nothing will ever walk again. A marker that is absent-file but FRESH is kept —
    /// that is the case a cut read that pulled nothing leaves behind, and it must survive.
    #[test]
    fn a_stale_marker_without_its_scope_file_is_dropped_and_a_fresh_one_is_kept() {
        let dir = tempdir::TempDir::new("lessons-stale-marker").unwrap();
        // Two DIFFERENT scopes: `scope()` is fixed, so two calls would share a marker path and the
        // second write would simply replace the first.
        let stale_scope = LessonScope {
            domain: "gone".into(),
            ..scope()
        };
        let fresh_scope = scope();
        pull_incomplete_marker(dir.path(), &stale_scope, 7);
        pull_incomplete_marker(dir.path(), &fresh_scope, 200);

        let stale_path = health_dir(dir.path()).join(format!("{}.pull", marker_name(&stale_scope)));
        age(stale_path, 2 * STALE_PULL_MARKER);

        let kept = incomplete_pulls(dir.path());
        assert_eq!(
            kept,
            vec![(marker_name(&fresh_scope), 200)],
            "only the fresh marker may survive; the stale one is gone and the fresh one kept"
        );
        assert!(
            !health_dir(dir.path())
                .join(format!("{}.pull", marker_name(&stale_scope)))
                .exists(),
            "the stale marker file itself must be removed, not just hidden from the report"
        );
    }

    /// #957 2b (968-v2 pt 1): an OWED marker keeps the pull marker alive however old it is.
    ///
    /// The mark is renewed only by a write, never by a start, so a scope whose last change was an
    /// outbound copy sits on an old mtime while its cut is still in force. The `.owed` set is the
    /// second sign of life and must outrank the age — else the age alone drops a live marker and
    /// vitals stops warning about a hold that is real. The row above is the contrast: both signs
    /// absent, and only then does the age decide.
    #[test]
    fn an_owed_scope_keeps_an_old_pull_marker_despite_no_scope_file() {
        let dir = tempdir::TempDir::new("lessons-owed-keeps-marker").unwrap();
        let scope = scope();
        pull_incomplete_marker(dir.path(), &scope, 200);
        pending_marker(dir.path(), &scope);

        let marked = health_dir(dir.path()).join(format!("{}.pull", marker_name(&scope)));
        age(marked.clone(), 2 * STALE_PULL_MARKER);

        let kept = incomplete_pulls(dir.path());
        assert_eq!(
            kept,
            vec![(marker_name(&scope), 200)],
            "an owed scope is live however old the marker; incomplete_pulls saw {kept:?}"
        );
        assert!(
            marked.exists(),
            "the marker file itself must survive, not just its row in the report"
        );
    }

    /// #957 2b (968-v2 pt 2): a FAILED pull clears the pull marker, and the push still runs.
    ///
    /// A failed pull cannot say the walk was cut, and the push below runs against the file — so a
    /// cut an earlier start marked no longer holds anything back, and a marker left standing warns
    /// about a hold that is over. The node writing is the witness that the push really ran.
    #[test]
    fn a_failed_pull_clears_the_marker_and_the_push_still_runs() {
        let dir = tempdir::TempDir::new("lessons-failed-pull").unwrap();
        let scope = scope();
        // An earlier start marked the scope cut; this start's read fails outright.
        pull_incomplete_marker(dir.path(), &scope, 200);
        assert_eq!(
            incomplete_pulls(dir.path()).len(),
            1,
            "precondition: marked"
        );
        // The file holds a set the push is meant to copy, so "the push ran" has a real body.
        LessonFileStore::open(dir.path().to_path_buf())
            .put_generation(
                &scope,
                &Generation::new(1, vec![lesson()], None, 8).unwrap(),
            )
            .unwrap();

        let node = Arc::new(DeafNode::new());
        let store = store_dyn(Arc::clone(&node) as Arc<dyn LessonNode>, dir.path());
        let outcome = store
            .sync_scope(&scope, true)
            .expect("a failed pull must not fail the whole sync");

        assert_eq!(
            outcome,
            SyncOutcome::Pushed,
            "the push runs against the file after a failed pull"
        );
        assert!(
            incomplete_pulls(dir.path()).is_empty(),
            "the hold is over, so its marker must be gone"
        );
        assert!(
            !node.rows().is_empty(),
            "the push really reached the node: {:?}",
            node.rows()
        );
    }

    /// Set `path`'s mtime back by `by`, so a test can make a marker look old without waiting.
    fn age(path: std::path::PathBuf, by: std::time::Duration) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now() - by))
            .unwrap();
    }

    /// #968 p1: a cut read leaves the marker, and the next COMPLETE read clears it — that pair is the
    /// whole of the state, now that nothing resumes.
    #[test]
    fn a_cut_read_is_marked_and_the_next_complete_read_clears_it() {
        let dir = tempdir::TempDir::new("lessons-pull-marker").unwrap();
        let scope = scope();
        let cut_read = store(cut_node(&scope), dir.path());
        cut_read.pull_scope(&scope).unwrap();

        let marked = incomplete_pulls(dir.path());
        assert_eq!(
            marked.len(),
            1,
            "a cut read must leave a marker; incomplete_pulls saw {marked:?}"
        );
        assert_eq!(
            marked[0].0,
            marker_name(&scope),
            "the marker must name its own scope"
        );
        assert!(
            marked[0].1 > 0,
            "the marker carries the rows the cut read saw, got {marked:?}"
        );

        // The next start reaches the domain's end: a node inside one page, over the same file store
        // root, so it is the same scope's marker being cleared.
        let whole = store(Arc::new(MemoryLessonNode::new()), dir.path());
        whole.pull_scope(&scope).unwrap();
        let after = incomplete_pulls(dir.path());
        assert!(
            after.is_empty(),
            "a complete read must clear the marker; it saw {after:?}"
        );
    }

    /// #968 H1: the owed marker is the sign a copy is still owed, so ONLY a push that ran may clear
    /// it. A cut read skips the push, and the marker must survive that — the old code returned `Ok`
    /// for the whole `sync_scope` and the caller wiped the marker anyway.
    #[test]
    fn a_scope_whose_push_is_skipped_keeps_its_owed_marker() {
        let dir = tempdir::TempDir::new("lessons-skip-keeps-owed").unwrap();
        let scope = scope();
        let owed = health_dir(dir.path()).join(format!("{}.owed", marker_name(&scope)));

        // A cut node: the pass pulls a front slice, so the push cannot answer "the node lacks this"
        // and is skipped, and the marker stays for a start that can.
        let cut_once = store(cut_node(&scope), dir.path());
        cut_once
            .append_generation(&scope, vec![lesson()], None, 8)
            .unwrap();
        cut_once.flush_node_copy();
        assert!(
            owed.exists(),
            "the push was skipped, so the copy is still owed and the marker must stay"
        );

        // Now a node the read reaches the end of: the push runs and the marker goes.
        let whole = store(Arc::new(MemoryLessonNode::new()), dir.path());
        whole.enqueue_push(&scope);
        whole.flush_node_copy();
        assert!(!owed.exists(), "a push that ran must clear the owed marker");
    }

    /// #968 M2: the upload path reads the completeness too. `migrate_from_file` compares a local file
    /// against the node's list, so a front slice would "prove" the node lacks sets it holds.
    #[test]
    fn an_incomplete_list_never_leads_to_an_upload() {
        let dir = tempdir::TempDir::new("lessons-cut-no-upload").unwrap();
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

        let node = cut_node(&scope);
        let before = node.rows().len();
        let migrating = store(Arc::clone(&node), dir.path());
        let migrated = migrating.migrate_from_file(&scope).unwrap();

        assert_eq!(
            migrated, 0,
            "a cut node read must not decide that anything is missing"
        );
        assert_eq!(
            node.rows().len(),
            before,
            "nothing may be uploaded off a front slice"
        );
    }
}
