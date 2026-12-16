//! The recall-by-id handle (#545) — a stable id on every shed payload, and a store that redeems it.
//!
//! ## The rule this implements
//!
//! "Never drop history unless recall returned a replacement" (`#545`). A shed without a
//! retrievable handle is information the model can no longer ask for, so every automated shed must
//! leave a token the model can see *and* a mechanism that resolves it.
//!
//! The contract is `docs/spec/core/recall-by-id-handle.md`. This module is the mechanism §2 option
//! (b): an id the model cites, resolved by a tool. It is deliberately **not** a path into a
//! temporary file (§1 forbids a handle whose backing may not survive), and it is deliberately not
//! `sage_recall`, which searches memory by meaning and cannot redeem an id (§2).
//!
//! ## Why the id is content-addressed
//!
//! §1 requires the handle be stable in three senses: across a provider retry, across a fold
//! re-cut, and for as long as the content is redeemable. A counter minted at serialisation fails
//! the first; an index into the tail fails all three and silently re-points at a *different* item
//! after the next `tail.remove(0)` (`virtualize.rs:1010`) — the worst available failure, because it
//! resolves successfully to the wrong bytes.
//!
//! Deriving the id from the payload itself gives all three for free: the same bytes always mint the
//! same id, so a retry and a re-cut cannot change it, and two identical shed payloads collapsing to
//! one entry is harmless (the content is the same, so redemption is correct either way). §1 warns
//! that a content hash is not a handle "unless something actually indexes by it" — this store is
//! that index, which is why the form is legitimate here.
//!
//! ## Scope
//!
//! A `RecallStore` is **turn-scoped**, matching the stub's own claim (§1: "stable for as long as it
//! is redeemable — not one moment longer, and the stub must not imply longer"). The caller owns one
//! for as long as the folded history that cites it is live.
//!
//! ## Where the bytes live (#545 layer 2)
//!
//! The in-memory shape above is right for a caller that only needs the index, but it is the
//! **wrong** backing for the resident release: `#277` sheds a payload precisely to stop retaining
//! it, so a store that moves those bytes from the history into a `BTreeMap` frees nothing. The
//! resident gate would still read green — it measures the *history* ledger, not RSS — while memory
//! grew, which is the failure `#277` R1 ruled out ("the gate could read green while memory grew").
//!
//! [`RecallStore::with_dir`] therefore gives the store a **disk spool**: `stash` writes the payload
//! to `<dir>/<id>.txt` and RAM keeps only the path, so a shed really does release the bytes. The
//! write is temp-then-rename, so a redeemed id never sees a torn file, and a write that fails falls
//! back to RAM rather than losing the content — a release may never drop what it cannot redeem.
//! `RecallStore::new` stays RAM-only, so every caller that wants the simple shape keeps it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Every handle begins with this, so a model (and a test) can recognize one by sight, and so a
/// resolver can reject a non-handle argument without a lookup.
pub const RECALL_ID_PREFIX: &str = "rc-";

/// Why a redemption failed. Never an empty string: §2 requires that an unresolvable id produce a
/// loud, actionable error, because empty content is indistinguishable from "the original was
/// empty" — the silent-lie pattern this contract exists to forbid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecallError {
    /// No entry for this id. Carries the id so the message the model sees can name it.
    Unknown(String),
    /// The id is in the index but its spool file could not be read back (removed, unreadable, or
    /// not valid UTF-8). Distinct from [`Self::Unknown`] because the content *did* exist here: a
    /// model told "unknown" would conclude it never shed this, which is a different fact.
    Unreadable {
        /// The id whose spool could not be read.
        id: String,
        /// The underlying I/O failure, verbatim, so the model sees the cause rather than a guess.
        reason: String,
    },
}

impl std::fmt::Display for RecallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(id) => write!(
                f,
                "recall id `{id}` is not in this turn's shed store — it was never shed here, \
                 or the turn that shed it has ended. The content cannot be recovered; do not \
                 assume it was empty."
            ),
            Self::Unreadable { id, reason } => write!(
                f,
                "recall id `{id}` was shed in this turn, but its spool could not be read back \
                 ({reason}). The content cannot be recovered; do not assume it was empty."
            ),
        }
    }
}

impl std::error::Error for RecallError {}

/// One shed payload and the id that redeems it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallEntry {
    /// The stable handle the model cites.
    pub id: String,
    /// The **original, unsummarised** bytes. §2 requires redemption return these verbatim; a
    /// resolver that summarises is compaction in a new coat and is excluded by §4.
    pub original: String,
}

/// Where one shed payload's bytes actually live.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Held {
    /// Kept in RAM — the [`RecallStore::new`] shape.
    Memory(String),
    /// Written to this spool file. RAM holds only the path, so the shed really freed the bytes.
    Spool(PathBuf),
}

/// The turn's shed store. Interior mutability because the eviction pass reaches a `&mut` block
/// rather than an owned store, and because the resolver tool redeems through a shared handle.
#[derive(Debug)]
pub struct RecallStore {
    /// The spool directory, when this store is disk-backed ([`Self::with_dir`]).
    dir: Option<PathBuf>,
    /// id → where its bytes are. Content-addressed, so the id is also the dedupe key.
    entries: Mutex<BTreeMap<String, Held>>,
}

impl Default for RecallStore {
    fn default() -> Self {
        Self {
            dir: None,
            entries: Mutex::new(BTreeMap::new()),
        }
    }
}

impl RecallStore {
    /// An empty, **RAM-backed** store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store that **spools payloads to `dir`** instead of keeping them in RAM.
    ///
    /// This is the backing the resident release needs: `#277` sheds a payload to stop retaining it,
    /// so the store holding the bytes would free nothing while the history ledger still read
    /// smaller. With a spool, `stash` writes the file and RAM keeps only its path.
    #[must_use]
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: Some(dir.into()),
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// Mint the stable id for `payload` and keep its bytes, returning the id.
    ///
    /// Idempotent: stashing the same payload twice is one entry, and the id is the same both times
    /// (that is the content-addressing contract, not an accident).
    pub fn stash(&self, payload: &str) -> String {
        let id = mint(payload);
        let mut guard = self.lock();
        if guard.contains_key(&id) {
            return id;
        }
        let held = match &self.dir {
            Some(dir) => match spool_write(dir, &id, payload) {
                Ok(path) => Held::Spool(path),
                // A write that fails must not lose the content: the stub is about to name this id,
                // and an id that redeems nothing is the exact defect this mechanism removes. So
                // fall back to RAM — the release still releases the *history*, and the handle
                // still resolves.
                Err(_) => Held::Memory(payload.to_string()),
            },
            None => Held::Memory(payload.to_string()),
        };
        guard.insert(id.clone(), held);
        id
    }

    /// The original bytes for `id`, verbatim and re-citable (the same id redeemed twice returns the
    /// same bytes). Fails loudly on an unknown id.
    pub fn redeem(&self, id: &str) -> Result<String, RecallError> {
        let guard = self.lock();
        match guard.get(id) {
            None => Err(RecallError::Unknown(id.to_string())),
            Some(Held::Memory(original)) => Ok(original.clone()),
            Some(Held::Spool(path)) => std::fs::read_to_string(path).map_err(|error| {
                RecallError::Unreadable {
                    id: id.to_string(),
                    // The error KIND, never `error.to_string()`: the `Display` of an I/O error
                    // embeds the path it failed on, and this message goes to the model. Handing the
                    // model a spool path would be the §1 mistake ("not a path unless the file
                    // provably survives the turn" — this one did not, which is why we are here) and
                    // would invite a `Read`/`Bash` attempt that cannot succeed. The kind is the part
                    // the model can actually act on: a permission/absent/decoding difference.
                    reason: error.kind().to_string(),
                }
            }),
        }
    }

    /// How many payloads are held — for the diagnostic line and for tests.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether the store holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Every entry, ordered by id (a `BTreeMap` orders by id, which is content-derived).
    ///
    /// Diagnostic only. An entry whose spool file can no longer be read is **omitted** rather than
    /// listed with empty content — this list is not a resolution path, and a fabricated empty
    /// original is the silent lie the contract forbids. [`Self::redeem`] is the resolution path and
    /// it fails loudly.
    #[must_use]
    pub fn entries(&self) -> Vec<RecallEntry> {
        self.lock()
            .iter()
            .filter_map(|(id, held)| {
                let original = match held {
                    Held::Memory(original) => original.clone(),
                    Held::Spool(path) => std::fs::read_to_string(path).ok()?,
                };
                Some(RecallEntry {
                    id: id.clone(),
                    original,
                })
            })
            .collect()
    }

    /// A poisoned lock is recovered rather than panicked on: the store is a cache of bytes that
    /// were already shed, and a panic here would take down the turn for a diagnostic side-channel.
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Held>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Write `payload` to `<dir>/<id>.txt`, atomically: a temp file in the same directory, then a
/// rename. A reader therefore never sees a partially written spool, so a redemption concurrent with
/// a shed either misses the entry or gets the whole original.
fn spool_write(dir: &Path, id: &str, payload: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{id}.txt"));
    let temp = dir.join(format!("{id}.tmp"));
    std::fs::write(&temp, payload)?;
    std::fs::rename(&temp, &path)?;
    Ok(path)
}

/// Whether `id` is shaped like a handle this store could have issued. Used by the resolver to
/// reject a non-handle argument before touching the map, and by the stub renderer's tests.
#[must_use]
pub fn is_recall_id(id: &str) -> bool {
    id.strip_prefix(RECALL_ID_PREFIX)
        .is_some_and(|rest| rest.len() == 16 && rest.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The stable id for a payload: FNV-1a over the bytes, so no dependency is added and the value is
/// identical on every platform and every run.
///
/// Public because the **stub renderer** mints the id at stub time without holding the store: the id
/// is a pure function of the bytes, so the eviction pass can name a handle before the original is
/// moved into the store. That is what keeps `shrink_stub` pure and its signature unchanged.
#[must_use]
pub fn mint(payload: &str) -> String {
    format!("{RECALL_ID_PREFIX}{:016x}", fnv1a(payload.as_bytes()))
}

/// FNV-1a, 64-bit. Chosen because it is a handful of lines with no crate dependency and no MSRV
/// concern; it is a content *index* here, not a security primitive.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_stable_for_the_same_payload() {
        let store = RecallStore::new();
        let a = store.stash("full tool output");
        let b = store.stash("full tool output");
        assert_eq!(
            a, b,
            "the same bytes must mint the same id (retry/re-cut stability)"
        );
        assert!(is_recall_id(&a));
    }

    #[test]
    fn redemption_returns_the_original_bytes_verbatim() {
        let store = RecallStore::new();
        let original = "line one\nline two\n\u{1f600} unicode tail";
        let id = store.stash(original);
        assert_eq!(
            store.redeem(&id).expect("a stashed id must redeem"),
            original,
            "redemption must be byte-for-byte, never a summary"
        );
    }

    #[test]
    fn redemption_is_re_citable() {
        let store = RecallStore::new();
        let id = store.stash("payload");
        let first = store.redeem(&id).unwrap();
        let second = store.redeem(&id).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn an_unknown_id_fails_loudly_and_never_returns_empty() {
        let store = RecallStore::new();
        let err = store.redeem("rc-0000000000000000").unwrap_err();
        assert_eq!(err, RecallError::Unknown("rc-0000000000000000".to_string()));
        let message = err.to_string();
        assert!(
            message.contains("not in this turn's shed store"),
            "the error must be actionable, got: {message}"
        );
        assert!(
            !message.is_empty(),
            "an empty answer is indistinguishable from an empty original"
        );
    }

    #[test]
    fn an_empty_payload_is_still_distinguishable_from_an_unknown_id() {
        let store = RecallStore::new();
        let id = store.stash("");
        assert_eq!(store.redeem(&id).unwrap(), "");
        assert!(store.redeem("rc-1111111111111111").is_err());
    }

    #[test]
    fn entries_are_listed_with_their_originals() {
        let store = RecallStore::new();
        let id = store.stash("abc");
        let out = store.entries();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, id);
        assert_eq!(out[0].original, "abc");
    }

    /// A unique scratch dir under the test tempdir. Not `/tmp` on this fleet (RAM-backed): the
    /// caller passes whatever dir it wants, so the test only needs somewhere writable.
    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-recall-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// #545 layer 2 / #277 R1: a **disk-backed** store must actually spool, not quietly fall back to
    /// RAM. The failure this guards is the one that reads green: if the write path were broken, every
    /// stash would take the RAM fallback, the history ledger would still shrink, and the release
    /// would free nothing while the gate reported success.
    #[test]
    fn a_spooled_store_writes_the_payload_to_disk_and_redeems_it() {
        let dir = scratch("spool");
        let store = RecallStore::with_dir(&dir);
        let original = "spooled payload\nwith lines  \n";
        let id = store.stash(original);

        let path = dir.join(format!("{id}.txt"));
        assert!(
            path.exists(),
            "the payload must reach the spool file, not stay in RAM: {path:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original,
            "the spool holds the original bytes"
        );
        assert_eq!(
            store.redeem(&id).unwrap(),
            original,
            "a spooled payload redeems verbatim"
        );
        assert_eq!(store.redeem(&id).unwrap(), original, "twice, re-citably");
        // No torn temp file is left behind by the temp-then-rename write.
        assert!(
            !dir.join(format!("{id}.tmp")).exists(),
            "the temp file is renamed, not left beside the spool"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same payload stashed twice is one spool file and one id — content addressing, not a
    /// second write that could disagree with the first.
    #[test]
    fn stashing_the_same_payload_twice_is_one_spooled_entry() {
        let dir = scratch("dedupe");
        let store = RecallStore::with_dir(&dir);
        let a = store.stash("same bytes");
        let b = store.stash("same bytes");
        assert_eq!(a, b, "content addressing mints one id for one payload");
        assert_eq!(store.len(), 1);
        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(files.len(), 1, "one spool file per payload: {files:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A spool file removed underneath the store is reported as **unreadable**, not as unknown: the
    /// id *was* shed here, and telling the model otherwise is a different lie.
    #[test]
    fn a_vanished_spool_file_is_unreadable_not_unknown() {
        let dir = scratch("vanished");
        let store = RecallStore::with_dir(&dir);
        let id = store.stash("gone in a moment");
        std::fs::remove_file(dir.join(format!("{id}.txt"))).unwrap();
        let error = store
            .redeem(&id)
            .expect_err("a removed spool must not resolve");
        match &error {
            RecallError::Unreadable { id: got, .. } => assert_eq!(got, &id),
            other => panic!("expected Unreadable, got {other:?}"),
        }
        assert!(
            error.to_string().contains("was shed in this turn"),
            "the message distinguishes this from an unknown id: {error}"
        );
        // #545: the message goes to the MODEL, so it must not carry the spool path. An I/O error's
        // own Display embeds the file it failed on, which would hand the model a path it cannot and
        // must not open — the handle is the id, never a path (§1).
        let rendered = error.to_string();
        assert!(
            !rendered.contains(dir.to_str().unwrap()),
            "the model-facing message leaks the spool path: {rendered}"
        );
        assert!(
            !rendered.contains(".txt"),
            "the model-facing message leaks a spool file name: {rendered}"
        );
        // The diagnostic list omits it rather than inventing empty content.
        assert!(
            store.entries().is_empty(),
            "an unreadable spool must not be listed as an empty original"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
