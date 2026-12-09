//! The per-session **file-edit history** (#232) — the store behind `/rewind`'s CODE half.
//!
//! Jack keeps a version history of every file it edits, so it can restore the code to the state it
//! was in before any earlier user turn. This module is the storage layer:
//! a content-addressed store, kept under the session dir
//! (`<config home>/file-history/<session-id>/`, `docs/spec/session/session-store.md` §9), that
//! snapshots each tracked file **before the first edit to it in a turn**.
//!
//! ## Model
//!
//! * [`FileHistory::snapshot`] captures a file's **pre-edit** bytes the first time it is edited in a
//!   turn, addressed by the SHA-256 of those bytes. Identical content is stored once, so a turn
//!   that rewrites a file with the same bytes costs nothing.
//! * A user turn is a **checkpoint**: [`FileHistory::checkpoint`] resolves, for every tracked file,
//!   the content current at that turn (the version captured at the start of it). A file the session
//!   *created* has `content == None` — "did not exist" — so a rewind to before its creation deletes
//!   it.
//! * The index (`index.json`) is the durable record; the blobs are `blobs/<sha256-hex>`. History
//!   therefore survives `--resume`/`--continue`: [`FileHistory::open`] reloads it.
//! * Not every change is one of ours. A file the *edit tools* never touched — a `bash` redirect, a
//!   `git checkout` — has no pre-change snapshot, so a rewind cannot restore it. [`FileHistory::note_external`]
//!   records those paths per turn; [`FileHistory::untracked`] (and [`Checkpoint::untracked`]) surface
//!   them so `/rewind` can warn "changed outside the edit tools — cannot be restored" rather than
//!   silently clobber them. Only paths are remembered, never their bytes: there is nothing to restore.
//!
//! ## Not a VCS
//!
//! Deliberately **not** hg or git (supervisor decision, #232 note 7952): no external binary, no
//! second repo in the user's tree for git to trip over, nothing that ever touches the user's own
//! git state, and only the files Jack edited are tracked — never the whole tree.
//!
//! ## Why an in-tree SHA-256
//!
//! Content addressing needs a stable 256-bit digest. No hashing crate is in the workspace lock and
//! it cannot be regenerated on the build host (compiling is forbidden there), so the digest is a
//! small, std-only SHA-256 — verified against the NIST test vectors in the tests below. It is an
//! integrity/dedup hash, not a security boundary.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// A 256-bit content address: the SHA-256 of a file's bytes at snapshot time.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// The content address of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        ContentHash(sha256::digest(bytes))
    }

    /// Lowercase hex, as written to disk and to the index.
    #[must_use]
    pub fn to_hex(self) -> String {
        let mut s = String::with_capacity(64);
        for b in self.0 {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    /// Parse 64 lowercase/uppercase hex chars back into an address.
    #[must_use]
    pub fn from_hex(s: &str) -> Option<Self> {
        if s.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        let bytes = s.as_bytes();
        for i in 0..32 {
            let hi = (bytes[2 * i] as char).to_digit(16)?;
            let lo = (bytes[2 * i + 1] as char).to_digit(16)?;
            out[i] = u8::try_from(hi * 16 + lo).ok()?;
        }
        Some(ContentHash(out))
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ContentHash({})", self.to_hex())
    }
}

/// The content of ONE tracked file as captured at the start of a turn (before that turn's first
/// edit to it). `content == None` means the file **did not exist** at that turn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileVersion {
    /// The user turn this version was captured at (the pre-turn content).
    pub turn: u64,
    /// The content address captured then, or `None` for "did not exist".
    pub content: Option<ContentHash>,
}

/// The state of every tracked file as of one user turn — the model `/rewind` restores to. Each
/// path maps to the content current at `turn` (`None` = the file did not yet exist).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Checkpoint {
    /// The user turn this checkpoint represents.
    pub turn: u64,
    /// Every tracked path's content at `turn` (`None` for a file that did not yet exist).
    pub files: BTreeMap<PathBuf, Option<ContentHash>>,
    /// Paths changed at this turn by something other than the edit tools (see
    /// [`FileHistory::note_external`]). A rewind to `turn` cannot restore these — the picker warns.
    pub untracked: Vec<PathBuf>,
}

/// The outcome of a code restore ([`FileHistory::restore`] / [`SessionHistory::restore`]): which
/// tracked paths were written back to their pre-`turn` bytes, and which were **removed** because
/// they did not exist at `turn`. Paths changed outside the edit tools are neither written nor
/// removed — they carry no snapshot, so a restore cannot touch them (the picker warns first).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct RestoreReport {
    /// Paths rewritten to the content current at the restored turn (sorted).
    pub written: Vec<PathBuf>,
    /// Paths deleted because they did not exist before the restored turn (sorted).
    pub removed: Vec<PathBuf>,
}

/// What [`FileHistory::restore`] does to one tracked path.
enum RestoreAct {
    /// Rewrite the path to the bytes stored under this address.
    Write(ContentHash),
    /// Remove the path — the session created it at or after the restored turn.
    Delete,
    /// Touch nothing — the path pre-existed, or was created before the restored turn.
    Leave,
}

/// The per-session file-edit history. One instance per session, rooted at the session's
/// `file-history/<session-id>/` directory.
#[derive(Debug)]
pub struct FileHistory {
    root: PathBuf,
    files: BTreeMap<PathBuf, Vec<FileVersion>>,
    /// Per user turn, the paths flagged as changed outside the edit tools — recorded so the flag
    /// survives `--resume` and the picker can still warn.
    untracked: BTreeMap<u64, BTreeSet<PathBuf>>,
}

impl FileHistory {
    /// Open (loading, if present) the history at `root`, creating the directory and its `blobs/`
    /// subdir as needed. A reload is how history survives `--resume`.
    pub fn open(root: PathBuf) -> io::Result<Self> {
        std::fs::create_dir_all(root.join("blobs"))?;
        let loaded = match std::fs::read_to_string(root.join(INDEX)) {
            Ok(raw) => load_index(&raw)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Loaded::default(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            root,
            files: loaded.files,
            untracked: loaded.untracked,
        })
    }

    /// The session's history directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Snapshot `path`'s **pre-edit** bytes for user turn `turn`. Idempotent *within a turn*: the
    /// first call for `(turn, path)` wins, so later edits to the same file in the same turn do not
    /// overwrite the pre-turn version the checkpoint will restore to. `current` is the file's bytes
    /// before the edit, or `None` if the file does not exist (a file the session is creating).
    ///
    /// `path` should be the same normalised key the tools will later restore by; the store treats
    /// it as opaque and never touches the working tree.
    pub fn snapshot(&mut self, turn: u64, path: &Path, current: Option<&[u8]>) -> io::Result<()> {
        if self
            .versions_of(path)
            .last()
            .is_some_and(|v| v.turn == turn)
        {
            return Ok(()); // already captured at this turn's start
        }
        // Write the blob BEFORE taking the mutable borrow on `self.files` below; `write_blob`
        // borrows `self` immutably and cannot overlap an outstanding `entry()` borrow (E0502).
        let content = match current {
            Some(bytes) => {
                let hash = ContentHash::of(bytes);
                self.write_blob(hash, bytes)?;
                Some(hash)
            }
            None => None,
        };
        let versions = self.files.entry(path.to_path_buf()).or_default();
        versions.push(FileVersion { turn, content });
        self.save()
    }

    /// The versions of `path`, oldest first (`@v1`, `@v2`, …). Empty if never tracked.
    #[must_use]
    pub fn versions_of(&self, path: &Path) -> &[FileVersion] {
        self.files.get(path).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The version of `path` current at `turn` — the latest captured at or before `turn`. `None`
    /// if the file was not yet tracked by then.
    #[must_use]
    pub fn version_at(&self, path: &Path, turn: u64) -> Option<FileVersion> {
        self.files
            .get(path)?
            .iter()
            .rev()
            .find(|v| v.turn <= turn)
            .copied()
    }

    /// Every tracked path, for callers that need to enumerate what the session has edited.
    pub fn tracked(&self) -> impl Iterator<Item = &Path> {
        self.files.keys().map(PathBuf::as_path)
    }

    /// The highest user turn this history has seen — the last snapshotted version turn or the last
    /// turn that flagged an external change. `0` for an empty history. A resumed session seeds its
    /// turn cursor from this so a new turn can never collide with a pre-resume one.
    #[must_use]
    pub fn last_turn(&self) -> u64 {
        let from_files = self
            .files
            .values()
            .flatten()
            .map(|v| v.turn)
            .max()
            .unwrap_or(0);
        let from_untracked = self.untracked.keys().copied().max().unwrap_or(0);
        from_files.max(from_untracked)
    }

    /// The checkpoint for user turn `turn`: every path tracked by then, mapped to its content at
    /// that turn (`None` = did not exist yet). Paths first tracked *after* `turn` are absent — a
    /// rewind that created them deletes them. [`Checkpoint::untracked`] carries the paths flagged
    /// by [`Self::note_external`] at that turn, which a rewind cannot restore.
    #[must_use]
    pub fn checkpoint(&self, turn: u64) -> Checkpoint {
        let mut files = BTreeMap::new();
        for (path, versions) in &self.files {
            if let Some(v) = versions.iter().rev().find(|v| v.turn <= turn) {
                files.insert(path.clone(), v.content);
            }
        }
        Checkpoint {
            turn,
            files,
            untracked: self.untracked(turn),
        }
    }

    /// **Restore the working tree** to how it looked before user turn `turn` — the CODE half of
    /// `/rewind` (#232). For every path this session has ever tracked (not only those present at
    /// `turn`), apply the version current at `turn` ([`Self::version_at`]):
    ///
    /// * a path with a captured version at or before `turn` is **rewritten** to those bytes;
    /// * a file the session **created** — its *earliest* version is `content == None`, the write
    ///   that found no file to snapshot — is **removed** when rewinding to **at or before** its
    ///   creation turn, and left in place (kept) when rewinding to a LATER turn, where it existed;
    /// * a PRE-EXISTING file merely first *edited* after `turn` is left alone: it was always on
    ///   disk, so a restore must not delete it.
    ///
    /// Iterating the *tracked* set rather than [`Self::checkpoint`]'s `files` map is what lets a
    /// rewind delete a file created after `turn`: `checkpoint(turn)` omits paths first tracked
    /// after `turn`, so such a file would otherwise survive the rewind.
    ///
    /// A path changed outside the edit tools has no snapshot, hence no `FileVersion`, so it is
    /// neither written nor removed here — its fate is *reported* (see [`Checkpoint::untracked`]),
    /// never silently overwritten. This method deliberately touches only the session's own tracked
    /// paths; the store still never scans the working tree.
    ///
    /// # Errors
    ///
    /// Propagates an IO error if a stored blob cannot be read or a write/remove fails.
    pub fn restore(&self, turn: u64) -> io::Result<RestoreReport> {
        let mut report = RestoreReport::default();
        for (path, versions) in &self.files {
            // The turn the session CREATED this path, if it did: the earliest version recorded
            // "no file to snapshot". `None` means the path pre-existed the session's first edit.
            let created_at = versions
                .first()
                .filter(|v| v.content.is_none())
                .map(|v| v.turn);

            // What to do with `path`: rewrite it, remove it, or leave it untouched.
            let act = match self.version_at(path, turn) {
                Some(FileVersion {
                    content: Some(hash),
                    ..
                }) => RestoreAct::Write(hash),
                // No captured content at `turn` (a `None` version, or none at all). Remove the path
                // ONLY when the session created it at or after `turn`; otherwise leave it — either
                // it pre-existed, or it was created earlier and so existed at `turn`.
                _ => match created_at {
                    Some(created) if turn <= created => RestoreAct::Delete,
                    _ => RestoreAct::Leave,
                },
            };
            match act {
                RestoreAct::Write(hash) => {
                    let bytes = self.content(hash)?;
                    if let Some(parent) = path.parent() {
                        if !parent.as_os_str().is_empty() {
                            std::fs::create_dir_all(parent)?;
                        }
                    }
                    std::fs::write(path, &bytes)?;
                    report.written.push(path.clone());
                }
                RestoreAct::Delete => {
                    if path.exists() {
                        std::fs::remove_file(path)?;
                        report.removed.push(path.clone());
                    }
                }
                RestoreAct::Leave => {}
            }
        }
        Ok(report)
    }

    /// Record paths a workspace scan reports as changed, keeping only those the edit tools did
    /// **not** snapshot at `turn` — i.e. changed by something else (`bash`, `git`) and therefore
    /// **not** restorable. A path the tools already snapshotted at `turn` has its pre-turn bytes in
    /// the store, so it is restorable and is not flagged. Idempotent per `(turn, path)`; returns
    /// the paths newly flagged (already-known ones are not repeated).
    ///
    /// The caller supplies the scan (the store never touches the working tree — see the module note
    /// on "Not a VCS"); this only classifies and remembers.
    pub fn note_external<P: AsRef<Path>>(
        &mut self,
        turn: u64,
        changed: impl IntoIterator<Item = P>,
    ) -> io::Result<Vec<PathBuf>> {
        // Classify first, without holding a borrow on `untracked` (a second `&self` field read via
        // `versions_of` cannot overlap the `entry()` borrow — E0502).
        let mut fresh: Vec<PathBuf> = Vec::new();
        for p in changed {
            let p = p.as_ref().to_path_buf();
            let snapshotted_this_turn = self.versions_of(&p).last().is_some_and(|v| v.turn == turn);
            if !snapshotted_this_turn {
                fresh.push(p);
            }
        }
        if fresh.is_empty() {
            return Ok(Vec::new());
        }
        let set = self.untracked.entry(turn).or_default();
        let mut newly = Vec::new();
        for p in fresh {
            if set.insert(p.clone()) {
                newly.push(p);
            }
        }
        self.save()?;
        Ok(newly)
    }

    /// The paths flagged as changed outside the edit tools at `turn` (see [`Self::note_external`]),
    /// sorted and de-duplicated. Empty if none were flagged.
    #[must_use]
    pub fn untracked(&self, turn: u64) -> Vec<PathBuf> {
        self.untracked
            .get(&turn)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The bytes stored under `hash`, if this session ever captured them.
    pub fn content(&self, hash: ContentHash) -> io::Result<Vec<u8>> {
        std::fs::read(self.blob_path(hash))
    }

    fn blob_path(&self, hash: ContentHash) -> PathBuf {
        self.root.join("blobs").join(hash.to_hex())
    }

    fn write_blob(&self, hash: ContentHash, bytes: &[u8]) -> io::Result<()> {
        let path = self.blob_path(hash);
        if path.exists() {
            return Ok(()); // content-addressed: identical bytes were stored once already
        }
        std::fs::write(path, bytes)
    }

    fn save(&self) -> io::Result<()> {
        let index = Index {
            v: 2,
            files: self
                .files
                .iter()
                .map(|(p, vs)| {
                    let path = p.to_string_lossy().into_owned();
                    let versions = vs.iter().map(Entry::from).collect();
                    (path, versions)
                })
                .collect(),
            untracked: self
                .untracked
                .iter()
                .map(|(turn, paths)| {
                    let turn = turn.to_string();
                    let paths: Vec<String> = paths
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    (turn, paths)
                })
                .collect(),
        };
        let raw = serde_json::to_string_pretty(&index).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file-history index: {e}"),
            )
        })?;
        std::fs::write(self.root.join(INDEX), raw)
    }
}

const INDEX: &str = "index.json";

#[derive(Serialize, Deserialize)]
struct Index {
    v: u32,
    files: BTreeMap<String, Vec<Entry>>,
    /// Turn → paths flagged as changed outside the edit tools. Absent in a v1 index (pre-#232
    /// outside-change coverage), so it defaults empty and old sessions load unchanged.
    #[serde(default)]
    untracked: BTreeMap<String, Vec<String>>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    turn: u64,
    content: Option<String>,
}

impl From<&FileVersion> for Entry {
    fn from(v: &FileVersion) -> Self {
        Entry {
            turn: v.turn,
            content: v.content.map(ContentHash::to_hex),
        }
    }
}

/// The two maps [`FileHistory::open`] reloads from `index.json`: the per-file version history and
/// the per-turn untracked flags. A named struct so the signature stays one line and the two maps
/// cannot be silently swapped at the call site.
#[derive(Default)]
struct Loaded {
    files: BTreeMap<PathBuf, Vec<FileVersion>>,
    untracked: BTreeMap<u64, BTreeSet<PathBuf>>,
}

fn load_index(raw: &str) -> io::Result<Loaded> {
    let index: Index = serde_json::from_str(raw).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file-history index: {e}"),
        )
    })?;
    let mut files = BTreeMap::new();
    for (path, entries) in index.files {
        let versions = entries
            .into_iter()
            .map(|e| {
                let content = match e.content {
                    Some(hex) => Some(ContentHash::from_hex(&hex).ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("file-history index: malformed content hash {hex:?}"),
                        )
                    })?),
                    None => None,
                };
                Ok(FileVersion {
                    turn: e.turn,
                    content,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        files.insert(PathBuf::from(path), versions);
    }
    let mut untracked = BTreeMap::new();
    for (turn, paths) in index.untracked {
        let turn: u64 = turn.parse().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file-history index: malformed untracked turn {turn:?}"),
            )
        })?;
        untracked.insert(turn, paths.into_iter().map(PathBuf::from).collect());
    }
    Ok(Loaded { files, untracked })
}

/// A **session-scoped** handle to the file-edit history: the store plus the turn cursor and the
/// workspace scan that the pure [`FileHistory`] deliberately does not perform.
///
/// The edit tools hold one of these (behind an `Arc`) so they can capture a file's **pre-edit**
/// bytes without knowing which turn they are in — [`Self::begin_turn`] advances the cursor. Once
/// per user turn the driver also calls [`Self::end_turn`]: it re-reads every tracked path (the
/// "workspace scan" the caller supplies to [`FileHistory::note_external`]), reports the ones whose
/// bytes changed since the last turn boundary *and* were not written by an edit tool this turn, and
/// remembers each tracked file's current bytes as the baseline for the next turn.
///
/// Kept separate from [`FileHistory`] so the store never touches the working tree; only this
/// session layer reads files, and only the paths this session has edited.
pub struct SessionHistory {
    inner: Mutex<Session>,
    /// The current 1-based user turn; 0 before the first [`Self::begin_turn`].
    turn: AtomicU64,
}

/// The mutable state behind [`SessionHistory`]'s one lock: the store plus the per-path content
/// baseline an external change is detected against.
struct Session {
    store: FileHistory,
    /// Per tracked path, the content observed at the last turn boundary — persisted (see
    /// [`SEEN`]) so the baseline survives `--resume`.
    seen: BTreeMap<PathBuf, ContentHash>,
}

/// The baseline file next to the store's `index.json`, mapping each tracked path to the hex of the
/// bytes seen at the last turn boundary.
const SEEN: &str = "seen.json";

impl SessionHistory {
    /// Open the history rooted at `root` (the session's `file-history/<session-id>/` dir), loading
    /// the store and the external-change baseline if present.
    pub fn open(root: PathBuf) -> io::Result<Self> {
        let store = FileHistory::open(root)?;
        let seen = load_seen(store.root())?;
        // Seed the cursor past any pre-resume turn, so a resumed session's first turn cannot
        // collide with a turn already recorded in the store.
        let last_turn = store.last_turn();
        Ok(Self {
            inner: Mutex::new(Session { store, seen }),
            turn: AtomicU64::new(last_turn),
        })
    }

    /// Advance to the next user turn (1-based) and return it. The edit tools' snapshots and the
    /// turn's external-change flags are keyed to this value.
    pub fn begin_turn(&self) -> u64 {
        self.turn.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The current user turn, or 0 before the first [`Self::begin_turn`].
    #[must_use]
    pub fn current_turn(&self) -> u64 {
        self.turn.load(Ordering::SeqCst)
    }

    /// Capture `path`'s **pre-edit** bytes at the current turn. Best-effort: called on the tool
    /// path, so an IO failure must not fail the edit it is recording. A no-op before
    /// [`Self::begin_turn`] (a tool used outside a session).
    pub fn snapshot(&self, path: &Path, before: Option<&[u8]>) {
        let turn = self.current_turn();
        if turn == 0 {
            return;
        }
        let mut session = self.lock();
        let _ = session.store.snapshot(turn, path, before);
    }

    /// Close the turn: scan the tracked files for changes the edit tools did not make.
    ///
    /// A tracked path whose current bytes differ from the baseline recorded at the previous turn
    /// boundary has changed since Jack last looked; [`FileHistory::note_external`] then drops the
    /// ones an edit tool snapshotted this turn (those are restorable), and the rest are flagged
    /// `untracked`. The baseline is updated to the current bytes afterward, so a change made while
    /// the session sat idle between turns is caught on the next turn. Returns the newly flagged
    /// paths.
    pub fn end_turn(&self, turn: u64) -> io::Result<Vec<PathBuf>> {
        let mut session = self.lock();
        let tracked: Vec<PathBuf> = session.store.tracked().map(Path::to_path_buf).collect();
        let mut candidates: Vec<PathBuf> = Vec::new();
        let mut updates: Vec<(PathBuf, Option<ContentHash>)> = Vec::with_capacity(tracked.len());
        for path in tracked {
            let current = std::fs::read(&path)
                .ok()
                .map(|bytes| ContentHash::of(&bytes));
            if let Some(prev) = session.seen.get(&path).copied() {
                if Some(prev) != current {
                    candidates.push(path.clone());
                }
            }
            updates.push((path, current));
        }
        let flagged = session.store.note_external(turn, candidates)?;
        for (path, current) in updates {
            match current {
                Some(hash) => session.seen.insert(path, hash),
                None => session.seen.remove(&path),
            };
        }
        save_seen(session.store.root(), &session.seen)?;
        Ok(flagged)
    }

    /// Flag `changed` — paths a workspace scan reports as modified **outside** the edit tools (a
    /// shell redirect, a `git checkout`) — against `turn`, so [`Self::untracked`] and the `/rewind`
    /// picker can warn instead of silently clobbering them (see [`FileHistory::note_external`],
    /// which drops the ones an edit tool snapshotted this turn). The caller supplies the scan: this
    /// layer never touches the working tree (see the module note on "Not a VCS"). Returns the paths
    /// newly flagged.
    pub fn note_external<P: AsRef<Path>>(
        &self,
        turn: u64,
        changed: impl IntoIterator<Item = P>,
    ) -> io::Result<Vec<PathBuf>> {
        let mut session = self.lock();
        session.store.note_external(turn, changed)
    }

    /// The checkpoint for user turn `turn` (see [`FileHistory::checkpoint`]).
    #[must_use]
    pub fn checkpoint(&self, turn: u64) -> Checkpoint {
        self.lock().store.checkpoint(turn)
    }

    /// **Restore the working tree** to before user turn `turn` — the CODE half of `/rewind`,
    /// applying [`FileHistory::restore`] under the session lock. Returns which tracked paths were
    /// written back and which were removed (a file created after `turn`). Paths changed outside the
    /// edit tools are untouched (no snapshot) and remain reported via [`Self::untracked`].
    ///
    /// The external-change baseline ([`Session::seen`]) is **cleared** afterward: a restore rewrites
    /// the very bytes that baseline tracks, so leaving it stale would make the next
    /// [`Self::end_turn`] mis-flag every restored file as changed outside the tools. An absent
    /// baseline re-establishes itself silently on the next turn.
    pub fn restore(&self, turn: u64) -> io::Result<RestoreReport> {
        let mut session = self.lock();
        let report = session.store.restore(turn)?;
        session.seen.clear();
        save_seen(session.store.root(), &session.seen)?;
        Ok(report)
    }

    /// The paths flagged as changed outside the edit tools at `turn` (see
    /// [`FileHistory::untracked`]).
    #[must_use]
    pub fn untracked(&self, turn: u64) -> Vec<PathBuf> {
        self.lock().store.untracked(turn)
    }

    /// Every path this session has edited, for callers that enumerate the tracked set.
    #[must_use]
    pub fn tracked(&self) -> Vec<PathBuf> {
        self.lock().store.tracked().map(Path::to_path_buf).collect()
    }

    /// The bytes stored under `hash`, if this session ever captured them.
    pub fn content(&self, hash: ContentHash) -> io::Result<Vec<u8>> {
        self.lock().store.content(hash)
    }

    /// The session's history directory.
    #[must_use]
    pub fn root(&self) -> PathBuf {
        self.lock().store.root().to_path_buf()
    }

    /// Lock the session, recovering from a poisoned lock: a panicking tool call must not poison
    /// the history for the rest of the session.
    fn lock(&self) -> MutexGuard<'_, Session> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn load_seen(root: &Path) -> io::Result<BTreeMap<PathBuf, ContentHash>> {
    let raw = match std::fs::read_to_string(root.join(SEEN)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    let hex: BTreeMap<String, String> = serde_json::from_str(&raw).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file-history seen: {e}"),
        )
    })?;
    let mut seen = BTreeMap::new();
    for (path, hash) in hex {
        let hash = ContentHash::from_hex(&hash).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file-history seen: malformed content hash {hash:?}"),
            )
        })?;
        seen.insert(PathBuf::from(path), hash);
    }
    Ok(seen)
}

fn save_seen(root: &Path, seen: &BTreeMap<PathBuf, ContentHash>) -> io::Result<()> {
    let hex: BTreeMap<String, String> = seen
        .iter()
        .map(|(p, h)| (p.to_string_lossy().into_owned(), h.to_hex()))
        .collect();
    let raw = serde_json::to_string_pretty(&hex).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file-history seen: {e}"),
        )
    })?;
    std::fs::write(root.join(SEEN), raw)
}

/// A std-only SHA-256 (FIPS 180-4). Integrity/dedup only — see the module note on why it is in-tree.
mod sha256 {
    // The SHA-256 round constants, 8 per line to mirror FIPS 180-4 §4.2.2. `rustfmt::skip` keeps
    // this fixed table byte-for-byte (a reflow would only add churn to a table read against the
    // spec).
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];

        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());

        for chunk in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for (i, word) in w.iter_mut().take(16).enumerate() {
                *word = u32::from_be_bytes([
                    chunk[4 * i],
                    chunk[4 * i + 1],
                    chunk[4 * i + 2],
                    chunk[4 * i + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }

            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            for (slot, val) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
                *slot = slot.wrapping_add(val);
            }
        }

        let mut out = [0u8; 32];
        for (i, word) in h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-file-history-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_matches_the_nist_vectors() {
        assert_eq!(
            ContentHash::of(b"").to_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            ContentHash::of(b"abc").to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // The 448-bit message from FIPS 180-4 (spans two blocks after padding).
        let m = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        assert_eq!(
            ContentHash::of(m).to_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn content_hash_round_trips_through_hex() {
        let h = ContentHash::of(b"hello");
        assert_eq!(ContentHash::from_hex(&h.to_hex()), Some(h));
        assert_eq!(ContentHash::from_hex("not-hex"), None);
        assert_eq!(ContentHash::from_hex("abc"), None);
    }

    #[test]
    fn snapshot_captures_the_first_edit_of_a_turn_only() {
        let dir = scratch("first-edit");
        let mut fh = FileHistory::open(dir.clone()).unwrap();
        let p = Path::new("src/a.rs");

        fh.snapshot(1, p, Some(b"v1")).unwrap();
        // A second edit in the SAME turn must not overwrite the pre-turn version.
        fh.snapshot(1, p, Some(b"v1-mid-turn")).unwrap();
        assert_eq!(fh.versions_of(p).len(), 1);
        assert_eq!(fh.versions_of(p)[0].turn, 1);

        fh.snapshot(2, p, Some(b"v2")).unwrap();
        assert_eq!(fh.versions_of(p).len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identical_content_is_stored_once() {
        let dir = scratch("dedup");
        let mut fh = FileHistory::open(dir.clone()).unwrap();
        fh.snapshot(1, Path::new("a.txt"), Some(b"same")).unwrap();
        fh.snapshot(1, Path::new("b.txt"), Some(b"same")).unwrap();

        let blobs: Vec<_> = std::fs::read_dir(dir.join("blobs")).unwrap().collect();
        assert_eq!(blobs.len(), 1, "identical bytes must share one blob");
        assert_eq!(fh.content(ContentHash::of(b"same")).unwrap(), b"same");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn checkpoint_selects_the_version_current_at_the_turn() {
        let dir = scratch("checkpoint");
        let mut fh = FileHistory::open(dir.clone()).unwrap();
        let p = Path::new("src/a.rs");
        fh.snapshot(1, p, Some(b"v1")).unwrap();
        fh.snapshot(2, p, Some(b"v2")).unwrap();

        // Restoring to before turn 1 yields the pre-turn-1 content (v1).
        assert_eq!(
            fh.checkpoint(1).files.get(p),
            Some(&Some(ContentHash::of(b"v1")))
        );
        // Restoring to before turn 2 yields the pre-turn-2 content (v2).
        assert_eq!(
            fh.checkpoint(2).files.get(p),
            Some(&Some(ContentHash::of(b"v2")))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_created_file_is_absent_in_an_earlier_checkpoint() {
        let dir = scratch("created");
        let mut fh = FileHistory::open(dir.clone()).unwrap();
        let p = Path::new("new.rs");
        // The first time Write touches it, it did not exist.
        fh.snapshot(3, p, None).unwrap();
        assert_eq!(fh.checkpoint(3).files.get(p), Some(&None));
        // It was not tracked at all before turn 3.
        assert_eq!(fh.checkpoint(2).files.get(p), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn history_survives_a_resume() {
        let dir = scratch("resume");
        let p = Path::new("src/a.rs");
        {
            let mut fh = FileHistory::open(dir.clone()).unwrap();
            fh.snapshot(1, p, Some(b"v1")).unwrap();
            fh.snapshot(2, p, Some(b"v2")).unwrap();
        }
        // A fresh open (as after `--resume`) sees the same history and can read its blobs.
        let fh = FileHistory::open(dir.clone()).unwrap();
        assert_eq!(fh.versions_of(p).len(), 2);
        assert_eq!(
            fh.version_at(p, 2).unwrap().content,
            Some(ContentHash::of(b"v2"))
        );
        assert_eq!(fh.content(ContentHash::of(b"v1")).unwrap(), b"v1");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_change_outside_the_tools_is_flagged_and_not_restorable() {
        let dir = scratch("external");
        let mut fh = FileHistory::open(dir.clone()).unwrap();
        let edited = Path::new("src/a.rs");
        let shelled = Path::new("src/b.rs");

        // Turn 1: an edit tool snapshots `edited`; `shelled` changed via `bash`, so the scan
        // reports both but only the shell-changed one lacks a snapshot.
        fh.snapshot(1, edited, Some(b"a")).unwrap();
        let flagged = fh
            .note_external(1, [edited, shelled])
            .expect("note_external");
        assert_eq!(flagged, vec![shelled.to_path_buf()]);

        // The picker reads it off the checkpoint: a rewind cannot restore `shelled`.
        let cp = fh.checkpoint(1);
        assert_eq!(cp.untracked, vec![shelled.to_path_buf()]);
        assert!(cp.files.contains_key(edited));
        assert!(
            !cp.files.contains_key(shelled),
            "no bytes were ever captured"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_path_already_snapshotted_this_turn_is_never_flagged() {
        let dir = scratch("external-tracked");
        let mut fh = FileHistory::open(dir.clone()).unwrap();
        let p = Path::new("src/a.rs");
        // The tools own this one this turn (pre-turn bytes are stored) → restorable, not flagged,
        // even though the scan lists it.
        fh.snapshot(4, p, Some(b"pre")).unwrap();
        let flagged = fh.note_external(4, [p]).unwrap();
        assert!(flagged.is_empty());
        assert!(fh.untracked(4).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn note_external_is_idempotent_within_a_turn() {
        let dir = scratch("external-idem");
        let mut fh = FileHistory::open(dir.clone()).unwrap();
        let p = Path::new("src/b.rs");
        assert_eq!(fh.note_external(1, [p]).unwrap(), vec![p.to_path_buf()]);
        // A second scan reporting the same path adds nothing.
        assert!(fh.note_external(1, [p]).unwrap().is_empty());
        assert_eq!(fh.untracked(1), vec![p.to_path_buf()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn untracked_flags_survive_a_resume() {
        let dir = scratch("external-resume");
        let p = Path::new("src/b.rs");
        {
            let mut fh = FileHistory::open(dir.clone()).unwrap();
            fh.note_external(2, [p]).unwrap();
        }
        let fh = FileHistory::open(dir.clone()).unwrap();
        assert_eq!(fh.untracked(2), vec![p.to_path_buf()]);
        assert_eq!(fh.checkpoint(2).untracked, vec![p.to_path_buf()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_v1_index_without_untracked_still_loads() {
        let dir = scratch("external-v1");
        std::fs::create_dir_all(dir.join("blobs")).unwrap();
        // A pre-#232 index: version 1, no `untracked` key at all.
        std::fs::write(
            dir.join("index.json"),
            r#"{"v":1,"files":{"src/a.rs":[{"turn":1,"content":null}]}}"#,
        )
        .unwrap();
        let fh = FileHistory::open(dir.clone()).unwrap();
        assert_eq!(fh.versions_of(Path::new("src/a.rs")).len(), 1);
        assert!(fh.untracked(1).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_history_flags_a_shell_change_between_turns() {
        let dir = scratch("session-shell");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let p = dir.join("src").join("a.rs");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"one").unwrap();

        // Turn 1: the edit tool snapshots the file (pre-edit == current) and writes it back.
        let t1 = sh.begin_turn();
        assert_eq!(t1, 1);
        sh.snapshot(&p, Some(b"one"));
        assert!(sh.end_turn(t1).unwrap().is_empty());
        assert!(sh.untracked(t1).is_empty());

        // A shell `sed` changes the file between turns; the tools never touch it.
        std::fs::write(&p, b"two").unwrap();

        // Turn 2 closes with the change flagged — restorable by nothing.
        let t2 = sh.begin_turn();
        assert_eq!(t2, 2);
        let flagged = sh.end_turn(t2).unwrap();
        assert_eq!(flagged, vec![p.clone()]);
        assert_eq!(sh.untracked(t2), vec![p.clone()]);
        assert_eq!(sh.checkpoint(t2).untracked, vec![p.clone()]);
        assert_eq!(sh.checkpoint(t1).untracked, Vec::<PathBuf>::new());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_history_does_not_flag_a_tool_edit() {
        let dir = scratch("session-tool");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let p = dir.join("a.rs");
        std::fs::write(&p, b"one").unwrap();

        let t1 = sh.begin_turn();
        sh.snapshot(&p, Some(b"one"));
        sh.end_turn(t1).unwrap();

        // Turn 2: an edit tool snapshots the pre-edit bytes, then writes — the change is OURS.
        let t2 = sh.begin_turn();
        sh.snapshot(&p, Some(b"one"));
        std::fs::write(&p, b"two").unwrap();
        let flagged = sh.end_turn(t2).unwrap();
        assert!(flagged.is_empty(), "a tool edit is restorable: {flagged:?}");
        assert!(sh.untracked(t2).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_history_records_a_created_file_as_absent() {
        let dir = scratch("session-created");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let p = dir.join("new.rs");

        let t1 = sh.begin_turn();
        sh.end_turn(t1).unwrap();

        // Turn 2: Write creates the file — `None` at its turn means "did not exist".
        let t2 = sh.begin_turn();
        sh.snapshot(&p, None);
        std::fs::write(&p, b"fresh").unwrap();
        assert!(sh.end_turn(t2).unwrap().is_empty());
        assert_eq!(sh.checkpoint(t2).files.get(&p), Some(&None));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_history_baseline_survives_a_resume() {
        let dir = scratch("session-resume");
        let p = dir.join("a.rs");
        std::fs::write(&p, b"one").unwrap();
        {
            let sh = SessionHistory::open(dir.clone()).unwrap();
            let t1 = sh.begin_turn();
            sh.snapshot(&p, Some(b"one"));
            sh.end_turn(t1).unwrap();
        }
        // The shell changes it while the session is gone; a fresh open (as after `--resume`)
        // still has the baseline and flags it.
        std::fs::write(&p, b"two").unwrap();
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let t2 = sh.begin_turn();
        assert_eq!(sh.end_turn(t2).unwrap(), vec![p.clone()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #232 acceptance: edit a file twice across two turns, then rewind to before the first — the
    /// contents are **byte-identical to the ORIGINAL**, and the report says what was written.
    #[test]
    fn restore_brings_a_file_back_to_its_pre_turn_bytes() {
        let dir = scratch("restore-bytes");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let p = dir.join("src").join("a.rs");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"original").unwrap();

        // Turn 1: the tool captures the pre-edit bytes, then writes its edit.
        let t1 = sh.begin_turn();
        sh.snapshot(&p, Some(b"original"));
        std::fs::write(&p, b"edit-one").unwrap();
        sh.end_turn(t1).unwrap();

        // Turn 2: another edit.
        let t2 = sh.begin_turn();
        sh.snapshot(&p, Some(b"edit-one"));
        std::fs::write(&p, b"edit-two").unwrap();
        sh.end_turn(t2).unwrap();

        // Rewind to BEFORE turn 1: the file is byte-identical to the original.
        let report = sh.restore(t1).unwrap();
        assert_eq!(report.written, vec![p.clone()]);
        assert!(report.removed.is_empty());
        assert_eq!(std::fs::read(&p).unwrap(), b"original");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// #232 acceptance: a file **created by Write** is removed on a rewind to before its creation —
    /// even though `checkpoint(turn)` does not list it (it was tracked only *after* the turn).
    #[test]
    fn restore_removes_a_file_created_after_the_turn() {
        let dir = scratch("restore-created");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let p = dir.join("new.rs");

        let t1 = sh.begin_turn();
        sh.end_turn(t1).unwrap();

        // Turn 2 creates the file (`None` == did not exist before the write).
        let t2 = sh.begin_turn();
        sh.snapshot(&p, None);
        std::fs::write(&p, b"fresh").unwrap();
        sh.end_turn(t2).unwrap();

        // The checkpoint at t1 does not list it — but the restore must still delete it.
        assert!(!sh.checkpoint(t1).files.contains_key(&p));
        let report = sh.restore(t1).unwrap();
        assert_eq!(report.removed, vec![p.clone()]);
        assert!(report.written.is_empty());
        assert!(!p.exists(), "a file created after the turn must be removed");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A restore touches only the session's tracked paths: a file the shell wrote and the tools
    /// never touched is left exactly as the shell left it, while a tracked file is rewritten.
    #[test]
    fn restore_leaves_a_never_tracked_shell_file_alone() {
        let dir = scratch("restore-scope");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let edited = dir.join("src.rs");
        let stranger = dir.join("shell-only.rs");
        std::fs::write(&edited, b"v0").unwrap();

        let t1 = sh.begin_turn();
        sh.snapshot(&edited, Some(b"v0"));
        std::fs::write(&edited, b"v1").unwrap();
        std::fs::write(&stranger, b"outside").unwrap();
        sh.end_turn(t1).unwrap();

        let report = sh.restore(t1).unwrap();
        assert_eq!(report.written, vec![edited.clone()]);
        assert!(report.removed.is_empty());
        assert_eq!(std::fs::read(&edited).unwrap(), b"v0");
        assert_eq!(std::fs::read(&stranger).unwrap(), b"outside");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// NEGATIVE CONTROL for the deletion rule: a file that PRE-EXISTED and was merely first *edited*
    /// after the target turn has no version at that turn — but it must NOT be deleted (it was always
    /// on disk). Only a file the session **created** is removed. Without this distinction the
    /// delete-on-rewind rule would erase every older file the session happened to edit later.
    #[test]
    fn restore_does_not_delete_a_preexisting_file_first_edited_later() {
        let dir = scratch("restore-preexisting");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let old = dir.join("old.rs");
        std::fs::write(&old, b"has-always-been-here").unwrap();

        let t1 = sh.begin_turn();
        sh.end_turn(t1).unwrap();

        // Turn 2 is the FIRST time an edit tool touches `old` — it snapshots the pre-existing bytes.
        let t2 = sh.begin_turn();
        sh.snapshot(&old, Some(b"has-always-been-here"));
        std::fs::write(&old, b"edited").unwrap();
        sh.end_turn(t2).unwrap();

        // Rewind to turn 1: `old` had no version then, but it was NOT created by us — leave it.
        let report = sh.restore(t1).unwrap();
        assert!(
            report.removed.is_empty(),
            "a pre-existing file is never deleted"
        );
        assert!(
            old.exists(),
            "a file that existed before the session must survive a rewind"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A file the session created at turn 2 and never edited again is KEPT by a rewind to turn 3
    /// (it existed by then) — the creation-turn rule is not "any `None` version ⇒ always delete".
    #[test]
    fn restore_keeps_a_created_file_when_rewinding_past_its_creation() {
        let dir = scratch("restore-created-kept");
        let sh = SessionHistory::open(dir.clone()).unwrap();
        let p = dir.join("made.rs");

        let t1 = sh.begin_turn();
        sh.end_turn(t1).unwrap();

        // Turn 2 creates it; turn 3 is a later, unrelated turn.
        let t2 = sh.begin_turn();
        sh.snapshot(&p, None);
        std::fs::write(&p, b"made").unwrap();
        sh.end_turn(t2).unwrap();
        let t3 = sh.begin_turn();
        sh.end_turn(t3).unwrap();

        // Rewind to t2 (before creation) removes it; recreate, then rewind to t3 keeps it.
        assert_eq!(sh.restore(t2).unwrap().removed, vec![p.clone()]);
        assert!(!p.exists());
        std::fs::write(&p, b"made-again").unwrap();
        let report = sh.restore(t3).unwrap();
        assert!(
            report.removed.is_empty(),
            "created at t2, exists at t3: keep"
        );
        assert!(p.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
