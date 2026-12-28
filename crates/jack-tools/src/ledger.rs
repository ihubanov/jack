//! The session **read-ledger** — which files have been `Read` (issue #41) and which files this
//! session's own tools **wrote** (#680).
//!
//! `Edit` and `Write` refuse to touch a file that has not been `Read` this session
//! (`docs/spec/tools/edit-write.md` §1). `ToolContext` carries no session state and tools are
//! reached through `&self`, so the ledger is a shared handle threaded into the filesystem
//! tools by [`default_set`](crate::default_set).
//!
//! ## The written half (#680)
//!
//! `Read`'s scope gate refuses a path outside the workspace root and every `--add-dir` root. The
//! motivating failure is self-inflicted: a session runs `mkdir -p /tmp/frames` and an image loop
//! writing `f%03d.png` through `Bash`, then cannot `Read` a frame back — the file it just produced
//! is outside the boundary. So the same handle also records paths this session's tools created,
//! and `Read`/`Grep` admit those **regardless of the switch**
//! ([`OUTSIDE_READ_ENV`](crate::outside_read::OUTSIDE_READ_ENV)), because a session reading its own
//! artifact is not the boundary this gate exists to defend.
//!
//! The written paths live in their own set ([`CreatedPaths`]), never in the read ledger: a read is
//! not a creation, and merging the two would make the "this session made it" claim vacuous.
//!
//! The set is bounded two ways, and by construction rather than by a cap that could silently drop
//! the path a caller needs. A `Write`/`Edit`/`NotebookEdit` contributes exactly one absolute path.
//! A `Bash` call contributes any **absolute** path the command names that now EXISTS — a bounded
//! lexical scan that deliberately refuses to parse a shell, so a variable, a pattern or a range
//! (`f%03d.png`, `*.png`) contributes nothing. The frame-loop case is served by the recorded
//! DIRECTORY instead: `mkdir -p /tmp/frames` records `/tmp/frames`, and a recorded directory admits
//! everything under it ([`created`]). What the scan misses costs a read that still needs the
//! switch; what it never does is admit a path the command did not create.

use std::collections::{hash_map, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// How much of a file a `Read` actually showed — the licence an `Edit` is gated on (#780 note
/// 44197).
///
/// The ledger used to record only the PATH, so ONE 40-line window licensed an edit at line 5 000
/// of a file the model had never seen. A read is not one thing: an `offset`/`limit` read shows a
/// window, and the default 2,000-line cap cuts a large file even when no window was asked for. So
/// the record carries what was shown, and an edit of a line outside it is still refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum License {
    /// The whole file was shown; any later edit of it is licensed.
    Whole,
    /// Only these 1-based, inclusive line ranges were shown.
    Ranges(Vec<(usize, usize)>),
}

/// The state a `Read` left a path in — its size and modification time at record time (#887).
///
/// **mtime + size, deliberately not a content hash.** The gate runs on every `Read` and every
/// refusal, so it must be cheap: hashing would add a second full pass over a file the `Read` has
/// just streamed, and the largest files in a session are exactly the ones a hash punishes.
/// `metadata` costs one syscall for both halves. The limit is stated rather than hidden: a
/// same-size edit landing inside the filesystem's timestamp granularity (a coarse-timestamp mount,
/// or two very fast writes) leaves the stamp equal and is NOT caught — that is the pre-#887
/// behaviour. So this can only ever *add* refusals; it never turns a caught change into a passed
/// one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

/// The stamp `path` carries right now, or `None` when it cannot be read (deleted, or unstat-able).
fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// A shared, mutable map of the files `Read` this session, each with the stamp it carried then.
///
/// A map rather than a set because the stamp is the whole point of #887: the ledger does not only
/// say *that* a file was read, it says what the file looked like when it was, and refuses a write
/// when the two disagree.
/// One file's ledger record: what was SHOWN of it (#780) and how it looked when last read (#887).
///
/// The two are one record rather than two maps because they are written by the same act and read
/// by the same gates — a `Read` both widens the licence and refreshes the stamp, so splitting them
/// would let a half-recorded state exist between two locks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// How much of the file the read showed.
    pub license: License,
    /// Its size and mtime then, or `None` when it could not be stat-ed at record time.
    pub stamp: Option<Stamp>,
}

/// A shared, mutable map of the files `Read` this session, each with its licence AND the stamp it
/// carried then.
///
/// A map rather than a set because both halves are load-bearing: the licence stops an edit outside
/// what was shown, and the stamp stops a write over content that moved since (#887).
pub type ReadLedger = Arc<Mutex<HashMap<PathBuf, Entry>>>;

/// A fresh, empty ledger.
#[must_use]
pub fn new_ledger() -> ReadLedger {
    Arc::new(Mutex::new(HashMap::new()))
}

/// The **session's** ledger: the same handle for the whole process.
///
/// A `ToolSet` is not permanent — a spawned child's set is rebuilt from `default_set`, and a
/// launcher may build one per invocation, each constructing new tools. While the ledger lived only
/// on the tools, every rebuild handed `Edit` an empty one and the file the session had just read
/// became unread again: the same re-read loop as a fold, by a different route. So the file tools a
/// default set is built from are wired to THIS handle, and a rebuild rejoins the session instead of
/// restarting it. A fresh PROCESS (`--invoke-tool`, a test binary) still starts empty, which is
/// what `docs/spec/tools/edit-write.md` §6 relies on.
#[must_use]
pub fn session_ledger() -> ReadLedger {
    static LEDGER: OnceLock<ReadLedger> = OnceLock::new();
    LEDGER.get_or_init(new_ledger).clone()
}

/// The paths Jack WROTE for this session and then NAMED to the model (#981).
///
/// Apart from [`CreatedPaths`] by what it promises. That set answers "did a command line name this
/// path?", so it can only ever hold what the model typed. A spill, a background shell's log and a
/// helper's cut report are written by Jack itself and then handed over as a PATH — the block says
/// "the rest is in <path>" — so the model never typed them and the created set can never carry
/// them. This set is that record, filled at the four places that print such a path.
pub type HandedOut = Arc<Mutex<HashSet<PathBuf>>>;

/// A fresh, empty handed-out set.
#[must_use]
pub fn new_handed_out() -> HandedOut {
    Arc::new(Mutex::new(HashSet::new()))
}

/// The **session's** handed-out set: one handle for the whole process, for the reason
/// [`session_ledger`] gives — a `ToolSet` is rebuilt (a child, a `/resume`) and a fresh set each
/// time would forget what the session was already handed.
///
/// The consequence to know when reading a refusal: within ONE process a spawned child sees the
/// lead's handed-out paths too. That is the right direction for this set — the report and the
/// journal are written FOR the lead — and it is the same sharing [`session_ledger`] already makes.
#[must_use]
pub fn session_handed_out() -> HandedOut {
    static SET: OnceLock<HandedOut> = OnceLock::new();
    SET.get_or_init(new_handed_out).clone()
}

/// The session's durable hand-out record, when one is installed.
///
/// `Mutex<Option<..>>` rather than `OnceLock`: a session CHANGES in one process (`/resume`,
/// `/clear`, a fork) and the record has to move with it.
static STORE: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

/// Record `path` as written by Jack and named to the model (#981).
///
/// Three bars, all of them about the path being the FILE Jack actually wrote:
///
/// 1. only a **regular file** is recorded — a path that is not on disk cannot be sent to;
/// 2. **no symlink**: the file is recorded only while it is a plain file, so a link dropped in its
///    place afterwards is caught by [`handed_out`], which re-checks;
/// 3. the **canonical** path is stored, and it must sit under the config home's own evidence
///    folders (see [`under_evidence_dir`]) — the second bar, so even a corrupted record cannot
///    nominate something outside the tree Jack writes evidence into.
///
/// The record is also appended to the session's side file when one is installed, so a resume reads
/// Jack's own typing instead of searching the transcript prose.
pub fn record_handed_out(set: &HandedOut, path: &std::path::Path) {
    let Some(canon) = admissible_canonical(path) else {
        return;
    };
    append_handed_out_record(&canon);
    insert_handed_out(set, canon);
}

/// The canonical form of `path` IF it passes the bars, else `None`.
fn admissible_canonical(path: &std::path::Path) -> Option<std::path::PathBuf> {
    // A path GIVEN as a link is already something else; canonicalising first would hide that.
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return None;
    }
    let canon = path.canonicalize().ok()?;
    admissible(&canon).then_some(canon)
}

/// The ONE place a hand-out enters the set, so the two records cannot drift — `record_handed_out`
/// and `rebuild_handed_out` both land here.
///
/// #1028: every insertion is mirrored into `jack-perm`, which decides the untrusted-path rule that
/// runs in FRONT of the read scope. The scope already honoured this record (#996) but the rule did
/// not, so Jack's own sentence sent the model to a log and the very next `Read` of it was refused.
/// The mirror hangs on the INSERT rather than on the record function, because a resume rebuilds the
/// paths straight to the set without appending to the record it is reading — with the mirror on
/// `record_handed_out` alone, every resumed path is exempt for the scope and refused by the rule.
///
/// Returns whether the path was new, which is what the rebuild counts.
fn insert_handed_out(set: &HandedOut, canon: std::path::PathBuf) -> bool {
    let inserted = set
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(canon.clone());
    jack_perm::peer_origin::note_handed_out(&canon);
    inserted
}

/// Whether `canon` is a plain file under one of the config home's evidence folders.
fn admissible(canon: &std::path::Path) -> bool {
    std::fs::symlink_metadata(canon).is_ok_and(|meta| meta.is_file()) && under_evidence_dir(canon)
}

/// The config home an evidence folder must sit under, taken from the RECORD's own location when one
/// is installed (`<config home>/projects/<slug>/<id>.<ext>`) and from the environment otherwise.
///
/// The store is preferred so the rule stays testable from a crate that cannot install a stand-in
/// home, and so the bound is the home of the session that actually wrote the record.
fn evidence_home() -> Option<std::path::PathBuf> {
    if let Some(store) = session_handed_out_store() {
        let home = store.parent()?.parent()?.parent()?;
        return Some(home.to_path_buf());
    }
    crate::policy_paths::config_home_from_process()
}

/// Whether an already-canonical `canon` sits under one of the config home's evidence folders —
/// `tool-output`, `monitor`, `jobs`, or the per-project `projects/<slug>/…/graph-reports/<file>`.
///
/// The exact path is still the whole test; this only bounds WHERE a record may point, so a corrupted
/// line cannot reach `~/.ssh`.
///
/// The home is stripped FIRST and only the rest is judged. Testing the whole path with `any(…)`
/// would be satisfied by the home's own spelling — a home ending in `jobs`, or any config home below
/// a folder called `monitor`, would make the bar always true and let `<config home>/settings.json`
/// through.
fn under_evidence_dir(canon: &std::path::Path) -> bool {
    let Some(home) = evidence_home() else {
        return false;
    };
    let Ok(below) = canon.strip_prefix(crate::canonical_or_self(&home)) else {
        return false;
    };
    let mut parts = below.components();
    match parts.next().and_then(|p| p.as_os_str().to_str()) {
        Some("tool-output" | "monitor" | "jobs") => true,
        Some("projects") => {
            // `<slug>` is the first component after `projects`; the report folder must then appear
            // with a file under it, which is the shape `done_rows::spill` writes.
            parts.next().is_some()
                && below
                    .components()
                    .skip(2)
                    .any(|p| p.as_os_str() == "graph-reports")
                && below
                    .parent()
                    .is_some_and(|p| p.file_name() == Some(std::ffi::OsStr::new("graph-reports")))
        }
        _ => false,
    }
}

/// Whether `path` is one Jack handed to this session — see [`record_handed_out`].
///
/// The target is re-tested as a plain file, so a handed-out file REPLACED by a symlink afterwards is
/// refused: the set can only vouch for what Jack wrote, and `Read` would otherwise follow the link.
#[must_use]
pub fn handed_out(set: &HandedOut, path: &std::path::Path) -> bool {
    let Some(canon) = admissible_canonical(path) else {
        return false;
    };
    set.lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&canon)
}

/// Where this session's durable hand-out record lives: a `0600` side file beside the transcript, like
/// `.reports.consumed`. `None` in a test binary and in any process that never opened a session.
pub fn session_handed_out_store() -> Option<std::path::PathBuf> {
    STORE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Point the process at `path` as this session's hand-out record and FORGET the previous session's
/// paths — see [`clear_handed_out`].
pub fn open_handed_out_store(path: std::path::PathBuf) {
    clear_handed_out();
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
}

/// Serialises every row that installs a hand-out record. The store is one process-wide `static` and
/// opening it CLEARS the set, so a row with a lock of its own would still lose its paths to another.
#[cfg(test)]
pub(crate) fn handed_out_gate() -> std::sync::MutexGuard<'static, ()> {
    static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Drop every recorded path. Called when the session CHANGES (`/resume`, `/clear`, a fork): the set
/// is process memory, so without this one session's paths are admitted in the next, possibly for
/// another project.
///
/// #1028: the perm mirror is process memory too, so it is cleared in the same breath. A mirror that
/// was only ever ADDED to kept the former session's paths, and a `Read` of another session's log was
/// exempt after the change although nothing handed it over here.
pub fn clear_handed_out() {
    let set = session_handed_out();
    let mut guard = set.lock().unwrap_or_else(|e| e.into_inner());
    guard.clear();
    jack_perm::peer_origin::clear_handed_out_paths();
}

/// Append `canon` to the side file, one path per line. Best-effort: an unwritable record costs the
/// resume, never the hand-out.
fn append_handed_out_record(canon: &std::path::Path) {
    use std::io::Write as _;
    let Some(path) = session_handed_out_store() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = jack_config::create_private_dir_all(dir);
    }
    let Ok(mut file) = jack_config::open_private_append(&path) else {
        return;
    };
    let _ = writeln!(file, "{}", canon.display());
}

/// Rebuild the handed-out set after a resume from the session's OWN record (#981).
///
/// The set lives in process memory and a `/resume` is a new process, so without this the model is
/// handed back a transcript that says "the rest is in <path>", opens it, and is refused.
///
/// The record is the typed one: Jack appends to it at the moment it hands a path out, so **nothing
/// is searched in the transcript prose**. A sentence is no proof of origin — a web page, a file, a
/// peer's message all land in the transcript too, and a page carrying
/// `The full output is written to: /home/u/.ssh/id_ed25519]` is read once and the key is admitted
/// otherwise. A transcript that predates the record admits nothing, which is only the present
/// behaviour.
///
/// Every line is re-tested by [`record_handed_out`] (still a plain file, still under the evidence
/// folders), so a line whose file is gone is skipped rather than admitted.
///
/// Returns how many paths were recovered, so a caller (and a row) can tell a real rebuild from a
/// vacuous one.
pub fn rebuild_handed_out(set: &HandedOut) -> usize {
    let Some(record) = session_handed_out_store() else {
        return 0;
    };
    let Ok(text) = std::fs::read_to_string(record) else {
        return 0;
    };
    let mut added = 0;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // Straight to the SET, not `record_handed_out`: that one APPENDS, and a rebuild that wrote
        // the record back into itself would double the file on every resume. It goes through
        // `insert_handed_out` all the same, so the perm mirror is rebuilt with the set (#1028).
        let Some(canon) = admissible_canonical(std::path::Path::new(line)) else {
            continue;
        };
        if insert_handed_out(set, canon) {
            added += 1;
        }
    }
    added
}

/// Record `path` as read WHOLE, with the stamp it carries NOW. A poisoned lock is recovered (the
/// map is trivial).
///
/// Both sides canonicalise, exactly as [`record_created`]/[`created`] do for the written set
/// (#780). Without it the key is the SPELLING a caller happened to hold: a read through a
/// symlinked scratch directory and an edit through the resolved one were two different keys, and
/// the edit was refused for a file the session had just read. A path that cannot be canonicalised
/// (it was deleted between the read and the check) is stored in its textual form, which is also
/// what [`has`] falls back to.
///
/// Re-recording REPLACES the stamp, and that is what makes a re-`Read` the fix (#887): afterwards
/// the file is unchanged again by definition and the next write proceeds.
pub fn record(ledger: &ReadLedger, path: &std::path::Path) {
    let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let stamp = stamp(path);
    let mut guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(
        key,
        Entry {
            license: License::Whole,
            stamp,
        },
    );
}

/// Re-stamp an existing entry in place, KEEPING the licence it carries (#887 after #780).
///
/// [`record`] records a file as read WHOLE, which is right for a `Write` (it replaces the file) but
/// wrong for an `Edit`: an edit does not show the rest of the file, so an edit of one line inside a
/// window must not upgrade the licence to `Whole`. Doing that was invisible until [#780 note 44197]
/// because nothing read the licence after a write — but [`rebase`] matches `License::Ranges` only,
/// so a `record` here made every rebase hit its `else { return }` and silently do nothing. The
/// window then stayed at its pre-edit lines while the file moved under it: the next edit inside the
/// window was refused, and the line one past it was licensed when it should not have been.
///
/// So: stamp refreshed (this session's own write must not read as #887 stale), licence untouched.
/// A path with no entry has no licence to keep — an `Edit` cannot reach one — so it inserts
/// `Whole` exactly as [`record`] would.
pub fn restamp(ledger: &ReadLedger, path: &std::path::Path) {
    let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let now = stamp(path);
    let mut guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    match guard.get_mut(&key) {
        Some(entry) => entry.stamp = now,
        None => {
            guard.insert(
                key,
                Entry {
                    license: License::Whole,
                    stamp: now,
                },
            );
        }
    }
}

/// Record that the read showed only lines `start..=end` (1-based) of `path`.
///
/// A file already recorded [`License::Whole`] stays whole — the session has seen all of it, and
/// demoting it to a window would narrow a licence that was wider.
///
/// The STAMP is refreshed on every recording, exactly as [`record`] does (#212). It used to be
/// written only in the vacant arm, so a ranged re-read of a file that had been rewritten out of
/// band widened the licence and left the stamp at its pre-rewrite value. The `#887` gate then
/// compared against that old snapshot forever: the model re-read, was refused again with identical
/// `now=` values, and no amount of ranging could clear it — the reported BB84 loop. A ranged read is
/// still a read, so it is what makes the file unchanged again; the stamp and the licence travel
/// together (see [`Entry`]) and this is the arm that was breaking that.
pub fn record_lines(ledger: &ReadLedger, path: &std::path::Path, start: usize, end: usize) {
    if start == 0 || end < start {
        return;
    }
    let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let now = stamp(path);
    let mut guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    match guard.entry(key) {
        hash_map::Entry::Occupied(mut seen) => {
            let entry = seen.get_mut();
            entry.stamp = now;
            if let License::Ranges(ranges) = &mut entry.license {
                if !ranges.contains(&(start, end)) {
                    ranges.push((start, end));
                }
            }
        }
        hash_map::Entry::Vacant(slot) => {
            slot.insert(Entry {
                license: License::Ranges(vec![(start, end)]),
                stamp: now,
            });
        }
    }
}

/// The record for `path`, under whichever spelling it was stored.
fn entry_for<'a>(guard: &'a HashMap<PathBuf, Entry>, path: &std::path::Path) -> Option<&'a Entry> {
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    guard.get(&target).or_else(|| guard.get(path))
}

/// Whether `path` has been read this session — AT ALL, at any range.
///
/// This is the `Write` answer: a `Write` replaces the whole file, so any read of it licenses the
/// write. `Edit` needs the sharper [`licenses`].
///
/// Matches on either the canonical form or the textual one, so the answer does not depend on which
/// spelling the read and the check happened to use (#780).
#[must_use]
pub fn has(ledger: &ReadLedger, path: &std::path::Path) -> bool {
    let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    entry_for(&guard, path).is_some()
}

/// How many lines `text` OCCUPIES.
///
/// A trailing newline TERMINATES its last line rather than opening another, so `"foo\n"` is one
/// line and `"foo\nbar"` is two. Getting this wrong by one is what made an edit of a window's last
/// line (`"…\n"`, the ordinary shape) look like it reached into the unshown line after it.
#[must_use]
pub fn line_span(text: &str) -> usize {
    text.matches('\n').count() + usize::from(!text.ends_with('\n'))
}

/// Whether an `Edit` replacing `needle` in `path` (whose current bytes are `content`) is licensed
/// (#780 note 44197).
///
/// A whole-file read licenses any needle. A ranged read licenses it only when EVERY occurrence lies
/// inside a range that was shown: `replace_all` rewrites all of them, and a needle spanning a range
/// boundary has an end that was never shown. A needle that occurs nowhere is still licensed by any
/// read of the file — `String to replace not found` is the more useful refusal and it comes after
/// this gate.
///
/// The lines of a match are counted from the CONTENT, the same text the read window was measured
/// against, so the two cannot disagree about what line 400 is.
#[must_use]
pub fn licenses(ledger: &ReadLedger, path: &std::path::Path, content: &str, needle: &str) -> bool {
    let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    let ranges = match entry_for(&guard, path).map(|entry| &entry.license) {
        Some(License::Whole) => return true,
        Some(License::Ranges(ranges)) => ranges,
        None => return false,
    };
    // An empty needle sits at every position and names no line; the caller refuses it as
    // non-unique after this gate, so the read of the FILE is the whole of the claim.
    if needle.is_empty() {
        return true;
    }
    content.match_indices(needle).all(|(index, _)| {
        let start = content[..index].matches('\n').count() + 1;
        let end = start + line_span(needle) - 1;
        ranges.iter().any(|(from, to)| *from <= start && end <= *to)
    })
}

/// Re-base the recorded ranges after an edit that SUCCEEDED, and license the rewritten text
/// (#780 note 44197).
///
/// Without this the record describes the file as it was BEFORE the edit: replacing line 12 with
/// four lines moves everything after line 12 down by three, so the very next edit inside the window
/// is refused as "not read" — the re-read loop again, one edit later, and only for the multi-line
/// replacements a model makes in a window it has just read.
///
/// `start` is the 1-based line of the first match, `removed`/`added` the line counts of the old and
/// new strings. A range entirely after the match shifts with it; a range the match overlaps keeps
/// its start and its end follows the delta. The rewritten text then licenses its own new range — the
/// needle WAS shown (that is how the model could write it), so the lines it now occupies are shown
/// too.
///
/// Only `License::Ranges` needs this: a `Whole` entry stays whole, and an unread file gains nothing
/// because an `Edit` cannot reach one.
pub fn rebase(
    ledger: &ReadLedger,
    path: &std::path::Path,
    start: usize,
    removed: usize,
    added: usize,
) {
    if start == 0 {
        return;
    }
    let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Entry {
        license: License::Ranges(ranges),
        ..
    }) = guard.get_mut(&key)
    else {
        return;
    };
    let end = start + removed.saturating_sub(1);
    // Signed: a replacement can shrink the file, and every following line then moves UP.
    let delta = added as isize - removed as isize;
    for (from, to) in ranges.iter_mut() {
        if *from > end {
            *from = (*from as isize + delta).max(1) as usize;
            *to = (*to as isize + delta).max(1) as usize;
        } else if *to >= start {
            *to = (*to as isize + delta).max(start as isize) as usize;
        }
    }
    if added > 0 {
        let new_end = start + added - 1;
        if !ranges.contains(&(start, new_end)) {
            ranges.push((start, new_end));
        }
    }
}

/// Whether the file is still exactly as it was when it was `Read` (#887).
///
/// `true` for a path with no stamp and for one never read at all — the §1 `NOT_READ` gate already
/// owns that case and its string is byte-pinned, so it must not be shadowed here. `false` once the
/// file changed, including if it has since been DELETED: the caller has to `Read` it again before
/// a write can mean anything.
///
/// Both halves are compared, and that is what makes this a guard rather than a nuisance. The
/// motivating failure is an append OUTSIDE the licensed read window — it moves nothing inside the
/// window, so the edit's `old_string` is still found and the patch lands cleanly on content the
/// model never saw. Size alone would miss a same-size in-place rewrite; the mtime alone would miss
/// an append on a coarse-timestamp mount.
#[must_use]
pub fn unchanged(ledger: &ReadLedger, path: &Path) -> bool {
    let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    match entry_for(&guard, path) {
        Some(Entry {
            stamp: Some(recorded),
            ..
        }) => stamp(path).is_some_and(|now| now == *recorded),
        Some(Entry { stamp: None, .. }) | None => true,
    }
}

/// The paths recorded in `ledger`, sorted, for a refusal's self-diagnosing `--debug` line (#780).
///
/// Sorted so two runs of the same session produce comparable evidence, and read under the same lock
/// as [`has`] so a concurrent `Read` cannot tear the snapshot.
#[must_use]
pub fn recorded(ledger: &ReadLedger) -> Vec<PathBuf> {
    let guard = ledger.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<PathBuf> = guard.keys().cloned().collect();
    out.sort();
    out
}

/// A shared, mutable set of paths this session's own tools WROTE (#680).
///
/// Deliberately a **separate** set from [`ReadLedger`], not a second meaning for it. A `Read`
/// records the path it read so a later `Edit` may proceed; folding that into the written set would
/// make every file the session ever read count as self-created, which is the very claim this set
/// exists to make honestly — and, because `ExitWorktree` narrows `allowed_roots`, a read recorded
/// under a wider scope would stay admitted after the scope shrank.
pub type CreatedPaths = Arc<Mutex<HashSet<PathBuf>>>;

/// A fresh, empty created-path set.
#[must_use]
pub fn new_created() -> CreatedPaths {
    Arc::new(Mutex::new(HashSet::new()))
}

/// Record `paths` as written by this session's own tools (#680).
///
/// **Only paths that EXIST are recorded**, and that is what keeps the record honest rather than
/// merely permissive: the caller passes the paths a command named, and a name that names nothing
/// is not licensed by this call.
///
/// **A recorded directory admits everything under it**, so the motivating case stays bounded. The
/// corpus failure is `mkdir -p /tmp/frames` followed by an OpenCV loop writing `f%03d.png`: the
/// loop names no concrete path any lexical scan could recover, but it names one directory, and the
/// directory is what the session made. Accepting descendants is also what stops the set growing
/// per frame — a thousand frames collapse onto the one entry that is already there.
///
/// Returns how many paths were newly added, so a caller (and a test) can tell a productive scan
/// from a vacuous one instead of asserting on a set that was always empty.
pub fn record_created(created: &CreatedPaths, paths: &[PathBuf]) -> usize {
    let mut guard = created.lock().unwrap_or_else(|e| e.into_inner());
    // The "already covered by a recorded directory" test reads the set while the insert below
    // writes it, so the two stay separate steps: one immutable scan to decide, then the insert.
    // Folding them into a single iterator chain is what the borrow checker refused.
    let mut added = 0;
    for raw in paths.iter().filter(|p| p.exists()) {
        let path = raw.canonicalize().unwrap_or_else(|_| raw.to_path_buf());
        if guard
            .iter()
            .any(|seen| path != *seen && path.starts_with(seen))
        {
            continue;
        }
        if guard.insert(path) {
            added += 1;
        }
    }
    added
}

/// Whether `path` is one this session's own tools wrote — see [`record_created`].
///
/// Both sides are canonicalised where they can be, because a command's absolutisation and a later
/// `Read` must agree about `/tmp/x` and `/private/tmp/x` (macOS) or a symlinked scratch directory.
/// A path that cannot be canonicalised (it was deleted, or it does not exist yet) falls back to the
/// textual form, which is the form [`record_created`] stored.
#[must_use]
pub fn created(created: &CreatedPaths, path: &std::path::Path) -> bool {
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let guard = created.lock().unwrap_or_else(|e| e.into_inner());
    guard.contains(path)
        || guard.contains(&target)
        || guard.iter().any(|seen| {
            target.starts_with(seen) || seen.canonicalize().is_ok_and(|c| target.starts_with(c))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory this test owns, removed when the guard drops (#900).
    fn scratch(tag: &str) -> crate::scratch::ScratchDir {
        crate::scratch::ScratchDir::scratch(&format!("jack-780-ledger-{tag}"))
    }

    /// #780: the key is the FILE, not the spelling. A read through a symlinked directory licenses
    /// a check through the real one and the reverse — the two sides canonicalise together.
    #[test]
    fn a_read_is_matched_across_a_symlinked_directory() {
        let real = scratch("real");
        let file = real.join("f.md");
        std::fs::write(&file, b"x").expect("write");
        let link_parent = scratch("link");
        let link = link_parent.join("via-link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let ledger = new_ledger();
        record(&ledger, &link.join("f.md"));
        assert!(
            has(&ledger, &file),
            "the real spelling must match a linked read"
        );

        let ledger = new_ledger();
        record(&ledger, &file);
        assert!(
            has(&ledger, &link.join("f.md")),
            "the linked spelling must match a real read"
        );
    }

    /// The tightening must not have become "everything matches": an unread file stays unread.
    #[test]
    fn an_unread_file_does_not_match() {
        let dir = scratch("unread");
        let read_file = dir.join("read.md");
        let other = dir.join("other.md");
        std::fs::write(&read_file, b"x").expect("write");
        std::fs::write(&other, b"x").expect("write");

        let ledger = new_ledger();
        record(&ledger, &read_file);
        assert!(has(&ledger, &read_file));
        assert!(!has(&ledger, &other));
    }

    /// #780 note 44197: a ranged read licenses an edit INSIDE the window and refuses one outside
    /// it — otherwise a 40-line window licensed a rewrite 5 000 lines away.
    #[test]
    fn a_ranged_read_licenses_only_its_own_lines() {
        let dir = scratch("ranged");
        let file = dir.join("big.md");
        let text: String = (1..=400).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&file, &text).expect("write");

        let ledger = new_ledger();
        record_lines(&ledger, &file, 100, 139);

        assert!(
            licenses(&ledger, &file, &text, "line 100\n"),
            "an edit at the first shown line must be licensed"
        );
        assert!(
            licenses(&ledger, &file, &text, "line 139\n"),
            "an edit at the last shown line must be licensed"
        );
        assert!(
            !licenses(&ledger, &file, &text, "line 140\n"),
            "an edit past the window must be refused"
        );
        assert!(
            !licenses(&ledger, &file, &text, "line 99\n"),
            "an edit before the window must be refused"
        );
        // A needle spanning the boundary has an end that was never shown.
        assert!(!licenses(&ledger, &file, &text, "line 139\nline 140\n"));
        // A whole-file read still licenses anything, and widens a narrow entry rather than
        // being narrowed by it.
        record(&ledger, &file);
        assert!(licenses(&ledger, &file, &text, "line 400\n"));
        record_lines(&ledger, &file, 1, 1);
        assert!(
            licenses(&ledger, &file, &text, "line 400\n"),
            "a window after a whole read must not narrow it"
        );
    }

    /// Two windows accumulate, and an unread file licenses nothing at all.
    #[test]
    fn ranges_accumulate_and_an_unread_file_licenses_nothing() {
        let dir = scratch("accumulate");
        let file = dir.join("a.md");
        let text = "one\ntwo\nthree\nfour\n";
        std::fs::write(&file, text).expect("write");

        let ledger = new_ledger();
        assert!(!licenses(&ledger, &file, text, "one"));
        record_lines(&ledger, &file, 1, 2);
        record_lines(&ledger, &file, 4, 4);
        assert!(licenses(&ledger, &file, text, "one\n"));
        assert!(licenses(&ledger, &file, text, "four"));
        assert!(
            !licenses(&ledger, &file, text, "three"),
            "the unshown middle stays unlicensed"
        );
    }

    /// #780 note 44197: a successful edit MOVES the lines after it, so the recorded ranges must move
    /// with it — otherwise the next edit inside the window it just licensed is refused as unread,
    /// and a long session loops re-reading exactly as it did before the fix.
    #[test]
    fn an_edit_shifts_the_ranges_after_it_and_licenses_its_own_text() {
        let dir = scratch("rebase");
        let file = dir.join("b.md");
        let before: String = (1..=40).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&file, &before).expect("write");

        let ledger = new_ledger();
        record_lines(&ledger, &file, 10, 30);
        // Replace line 20 (one line) with three: everything after it moves DOWN by two.
        rebase(&ledger, &file, 20, 1, 3);

        let after = before.replace("line 20\n", "line 20\nnew a\nnew b\n");
        assert!(
            licenses(&ledger, &file, &after, "line 30\n"),
            "the window's old last line has moved with the text and stays licensed"
        );
        assert!(
            licenses(&ledger, &file, &after, "new b\n"),
            "the text this edit wrote is licensed"
        );
        assert!(
            !licenses(&ledger, &file, &after, "line 9\n"),
            "the line before the window is still unlicensed"
        );
        assert!(
            !licenses(&ledger, &file, &after, "line 33\n"),
            "the shifted tail beyond the window is still unlicensed"
        );

        // A shrinking replacement moves the tail back UP; nothing runs off the front.
        record_lines(&ledger, &file, 1, 3);
        rebase(&ledger, &file, 1, 5, 1);
        assert!(
            licenses(
                &ledger,
                &file,
                &after.replacen("line 1\nline 2\n", "one\n", 1),
                "one\n"
            ),
            "a range overlapping the match keeps its start"
        );
    }

    /// A whole-file entry needs no rebasing and must not be demoted to the edited range by it.
    #[test]
    fn a_rebase_leaves_a_whole_file_entry_whole() {
        let dir = scratch("rebase-whole");
        let file = dir.join("w.md");
        std::fs::write(&file, "a\nb\n").expect("write");

        let ledger = new_ledger();
        record(&ledger, &file);
        rebase(&ledger, &file, 1, 1, 5);
        assert!(licenses(&ledger, &file, "a\na\na\nb\na\na\n", "b\na"));
    }

    /// The refusal line's snapshot is sorted and holds exactly what was recorded (#780).
    #[test]
    fn the_recorded_snapshot_is_sorted_and_complete() {
        let dir = scratch("snapshot");
        let ledger = new_ledger();
        for name in ["c.md", "a.md", "b.md"] {
            let path = dir.join(name);
            std::fs::write(&path, b"x").expect("write");
            record(&ledger, &path);
        }
        let snapshot = recorded(&ledger);
        assert_eq!(snapshot.len(), 3);
        let mut sorted = snapshot.clone();
        sorted.sort();
        assert_eq!(snapshot, sorted, "the snapshot must be sorted");
    }
}
