//! The per-session **file-edit history** (#232) — the store behind `/rewind`'s CODE half.
//!
//! claude-local keeps a version history of every file it edits and can restore the code to the
//! state it was in before any earlier user turn; Jack had none. This module is the storage layer:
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

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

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
}

/// The per-session file-edit history. One instance per session, rooted at the session's
/// `file-history/<session-id>/` directory.
#[derive(Debug)]
pub struct FileHistory {
    root: PathBuf,
    files: BTreeMap<PathBuf, Vec<FileVersion>>,
}

impl FileHistory {
    /// Open (loading, if present) the history at `root`, creating the directory and its `blobs/`
    /// subdir as needed. A reload is how history survives `--resume`.
    pub fn open(root: PathBuf) -> io::Result<Self> {
        std::fs::create_dir_all(root.join("blobs"))?;
        let files = match std::fs::read_to_string(root.join(INDEX)) {
            Ok(raw) => load_index(&raw)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { root, files })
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

    /// The checkpoint for user turn `turn`: every path tracked by then, mapped to its content at
    /// that turn (`None` = did not exist yet). Paths first tracked *after* `turn` are absent — a
    /// rewind that created them deletes them.
    #[must_use]
    pub fn checkpoint(&self, turn: u64) -> Checkpoint {
        let mut files = BTreeMap::new();
        for (path, versions) in &self.files {
            if let Some(v) = versions.iter().rev().find(|v| v.turn <= turn) {
                files.insert(path.clone(), v.content);
            }
        }
        Checkpoint { turn, files }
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
            v: 1,
            files: self
                .files
                .iter()
                .map(|(p, vs)| {
                    let path = p.to_string_lossy().into_owned();
                    let versions = vs.iter().map(Entry::from).collect();
                    (path, versions)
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

fn load_index(raw: &str) -> io::Result<BTreeMap<PathBuf, Vec<FileVersion>>> {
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
    Ok(files)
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
}
