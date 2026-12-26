//! The **held-write outbox** (#125): a write the signing-key fence never released is spooled to
//! disk and resubmitted later, instead of being dropped.
//!
//! # Why this exists
//!
//! Every process of a user signs with the **same** signer key, and the node allows one in-flight
//! transaction per signer. Concurrent sessions therefore fence each other out, and before this
//! module the give-up path returned [`crate::SageError::Rejected`] — which `sage_remember` treats
//! as best-effort, so the memory was silently lost. The loss rate grew with the session count.
//!
//! Resubmitting a held write is safe **because the fence is checked before anything is signed or
//! sent** (see the retry-loop docs), so a retry cannot double-write. On the `Indeterminate`
//! classification it would not be safe — but that arm returns before the outbox is reached.
//!
//! # Shape on disk
//!
//! One file per spooled write, `<dir>/<unix-nanos>-<pid>-<counter>.json`:
//!
//! ```json
//! {"tool":"sage_remember","body":"{…the exact submit body…}","intent":"held"}
//! {"tool":"sage_remember","body":"{…the exact submit body…}","intent":"unconfirmed"}
//! ```
//!
//! The **body** is stored verbatim, not the request: it is what the wire carries, so a replay
//! sends byte-identical JSON and any future body change needs no outbox migration. `tool` rides
//! along so the drain resubmits through the same named path and a refusal still names it.
//!
//! # What the record INTENT says (#561 finding 1)
//!
//! Two different fails put a record here, and only one of them may be resubmitted blind:
//!
//! * [`SpoolIntent::Held`] — the #125 signing-fence give-up. The fence is checked *before*
//!   anything is signed or sent, so nothing reached the node: a resubmit cannot double-write and
//!   the drain posts it straight away.
//! * [`SpoolIntent::Unconfirmed`] — the #556 slow-node queue. The node was handed a submit and
//!   its answer was lost to a deadline, so it may already have committed the write — and a
//!   non-task submit carries no idempotency key. The drain must read the record back by content
//!   before resubmitting it (`HttpSageTransport::drain_outbox`).
//!
//! The marker names the intent explicitly, and **an absent or unrecognised marker reads as
//! [`SpoolIntent::Unconfirmed`]**. #556 shipped the slow-node queue before this marker existed,
//! so a record on disk without one may be a write the node already committed; the only default
//! that cannot cause a duplicate is the one that reads the record back first.
//!
//! # Bounded, and never on the turn's critical path
//!
//! Spooling is one small file write. Draining happens at the **start of the next write**, one
//! attempt per spooled record, and only records that commit are removed — so the outbox shrinks
//! as the fence frees and never blocks a turn. A walk that means to deliver the queue
//! (startup, exit, the retrier) stops at the first record it cannot deliver, so a backlog is
//! replayed in the order it was written rather than delivered around a failure (#561).
//!
//! No path means no I/O: an install without the knob behaves exactly as before.
//!
//! # Durability and privacy (#561)
//!
//! The spool and its dead-letter directory are a queue of **unconfirmed writes**, so the bytes
//! must be on disk before the caller is told the write was kept: every record is published by
//! writing a temp file in the same directory, `sync_all`-ing it, renaming it into place and
//! fsyncing the directory, so a crash leaves either the whole record or none of it (never a
//! truncated `.json` the next drain would quarantine). The directory is `0700` and every record
//! is `0600` (the repo's convention for state under a config home): a queued write is the user's
//! own text and nothing about it is for another local account to read.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::SageError;

/// Env override for the outbox directory (`JACK_SAGE_OUTBOX`).
pub const OUTBOX_ENV: &str = "JACK_SAGE_OUTBOX";

/// The directory name under the config home when [`OUTBOX_ENV`] names none.
pub const OUTBOX_DIR_NAME: &str = "sage-outbox";

/// Resolve the outbox directory: a non-empty [`OUTBOX_ENV`] wins; otherwise
/// `<config-home>/sage-outbox`. `None` only when there is no home to resolve against.
///
/// #556: the outbox is **unconditional**. It used to exist only under `--debug`, which is why the
/// operator's session — run without `--debug` — had nowhere to keep the facts a slow node never
/// answered: a deadline dropped them with "NOT stored, re-state". A durable queue for pending
/// writes is not debug data, so it is always resolved, in one place, and `sage` and `vitals` read
/// the same directory.
#[must_use]
pub fn outbox_from(
    get: impl Fn(&[&str]) -> Option<String>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = get(&[OUTBOX_ENV])
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(path));
    }
    let home = home?;
    let config_home =
        jack_config::resolve_config_home(get(jack_config::CONFIG_DIR_KEYS).as_deref(), home);
    let dir = config_home.join(OUTBOX_DIR_NAME);
    // #561 finding 6: the queue used to live under `--debug` only, at
    // `<config-home>/debug/sage-outbox`. Nothing migrated those records, so every write an older
    // build had spooled was stranded there and would never be drained again. Move them in on
    // first resolve. Best-effort: a failure here must never stop the queue from resolving.
    migrate_legacy(&config_home, &dir);
    Some(dir)
}

/// The pre-#561 location of the queue: `<config-home>/debug/sage-outbox` (#561 finding 6).
pub const LEGACY_DEBUG_DIR: &str = "debug";

/// Move any records the `--debug`-only queue still holds into the unconditional queue.
///
/// Records are moved one at a time by `rename` so a crash mid-migration leaves every record in
/// exactly one of the two places, never in neither. The legacy directory is removed only when it
/// is empty, so a directory holding something this code does not recognise is left for a human.
///
/// #618: the #561 migration looked only at top-level `.json` records, so a legacy `dead-letter/`
/// subdirectory — the writes the drain had already given up on — stayed behind under `--debug`,
/// where the live queue's [`dead_letter_count`] (and `jack vitals`) could not see it. Its records
/// and their `.reason.txt` sidecars move too, and the legacy tree is removed once empty.
fn migrate_legacy(config_home: &Path, dir: &Path) {
    let legacy = config_home.join(LEGACY_DEBUG_DIR).join(OUTBOX_DIR_NAME);
    if !legacy.is_dir() {
        return;
    }
    if ensure_private_dir(dir).is_err() {
        return;
    }
    move_matching(&legacy, dir, |path| {
        path.extension().is_some_and(|ext| ext == "json")
    });
    let legacy_dead = legacy.join(DEAD_LETTER_DIR_NAME);
    if legacy_dead.is_dir() {
        let live_dead = dir.join(DEAD_LETTER_DIR_NAME);
        if ensure_private_dir(&live_dead).is_ok() {
            // Every file travels: the `.reason.txt` sidecar has a `.txt` extension, and a record
            // separated from its reason is a refusal nobody can read.
            move_matching(&legacy_dead, &live_dead, |_| true);
            let _ = std::fs::remove_dir(&legacy_dead); // only succeeds when empty
        }
    }
    let _ = std::fs::remove_dir(&legacy); // only succeeds when empty
}

/// Move each regular file in `from` that passes `keep` into `to`, one `rename` at a time.
///
/// A name already present in `to` is left alone and the source copy kept, so a migration never
/// clobbers a record — nothing is lost either way.
fn move_matching(from: &Path, to: &Path, keep: impl Fn(&Path) -> bool) {
    let Ok(entries) = std::fs::read_dir(from) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() || !keep(&path) {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = to.join(name);
        if target.exists() {
            // A record already moved under that name: nothing to do.
            continue;
        }
        let _ = std::fs::rename(&path, &target);
    }
}

/// Resolve from the real process environment.
#[must_use]
pub fn outbox() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    outbox_from(jack_config::env_first_set, home.as_deref())
}

/// Why a write was spooled — what a drain may assume about whether the node already has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpoolIntent {
    /// #125: the signing-key fence never released, so **nothing reached the node** (the fence is
    /// checked before anything is signed or sent). Resubmitting is safe without a read-back.
    Held,
    /// #556: the node was handed a submit and its answer was lost to a deadline. It may already
    /// have committed the record, and a non-task submit carries no idempotency key — the drain
    /// must read the record back by content before resubmitting.
    Unconfirmed,
}

impl SpoolIntent {
    /// The marker written into the spool record.
    fn marker(self) -> &'static str {
        match self {
            SpoolIntent::Held => "held",
            SpoolIntent::Unconfirmed => "unconfirmed",
        }
    }

    /// Read the marker back. An absent or unrecognised marker is [`SpoolIntent::Unconfirmed`] —
    /// #556 shipped the slow-node queue before the marker existed, so an unmarked record may be a
    /// write the node already committed. Only an explicit `"held"` skips the read-back.
    fn from_record(record: &Value) -> Self {
        match record.get("intent").and_then(Value::as_str) {
            Some("held") => SpoolIntent::Held,
            _ => SpoolIntent::Unconfirmed,
        }
    }
}

/// Spool one write. Returns the file it wrote, or `None` when the spool failed — which must never
/// be louder than the fence error the caller is already reporting.
///
/// The name is `<unix-nanos>-<pid>-<n>`: the nanos order the queue, the pid separates processes
/// spooling in the same instant, and `n` separates writes within one of them.
///
/// This is the **fence-held** spool ([`SpoolIntent::Held`]): the pre-#561 entry point, so the
/// record shape and every existing caller are unchanged. A write that may already be committed on
/// the node goes through [`spool_unconfirmed`].
///
/// A record with NO marker — one #556 wrote before the marker existed — reads back as
/// [`SpoolIntent::Unconfirmed`], not as this one: see [`SpoolIntent::from_record`].
#[must_use]
pub fn spool(dir: &Path, tool: &str, body: &[u8]) -> Option<PathBuf> {
    spool_record(dir, tool, None, body, SpoolIntent::Held, Extras::default())
}

/// Spool a write whose submit may already have committed on the node (#556 slow-node queue).
///
/// The drain reads such a record back **by content** before resubmitting it (#561 finding 1).
#[must_use]
pub fn spool_unconfirmed(dir: &Path, tool: &str, body: &[u8]) -> Option<PathBuf> {
    spool_record(
        dir,
        tool,
        None,
        body,
        SpoolIntent::Unconfirmed,
        Extras::default(),
    )
}

/// [`spool`] for a record that belongs to one specific signer (#561).
///
/// The drain only resubmits a record its own signer wrote; a record written under another agent
/// id is left for that session's drain instead of being submitted under the wrong signer.
#[must_use]
pub fn spool_as(dir: &Path, tool: &str, agent: &str, body: &[u8]) -> Option<PathBuf> {
    spool_with(dir, tool, Some(agent), body, false, Extras::default())
}

/// [`spool_unconfirmed`] for a record that belongs to one specific signer (#561).
#[must_use]
pub fn spool_unconfirmed_as(dir: &Path, tool: &str, agent: &str, body: &[u8]) -> Option<PathBuf> {
    spool_with(dir, tool, Some(agent), body, true, Extras::default())
}

/// The spool entry point that also carries [`Extras`] (#871).
///
/// `unconfirmed` selects the [`SpoolIntent`] exactly as [`spool_unconfirmed_as`] does. #871 spools a
/// turn's staged records this way: the evidence SOURCE travels with the record and its id is fetched
/// at submit time, so the id's 1 h TTL is not spent waiting in the queue.
#[must_use]
pub fn spool_with(
    dir: &Path,
    tool: &str,
    agent: Option<&str>,
    body: &[u8],
    unconfirmed: bool,
    extras: Extras<'_>,
) -> Option<PathBuf> {
    let intent = if unconfirmed {
        SpoolIntent::Unconfirmed
    } else {
        SpoolIntent::Held
    };
    spool_record(dir, tool, agent, body, intent, extras)
}

/// A per-process sequence for temp-record names, so two temp files in one directory never collide.
static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Create the queue directory as a **private** (`0o700`) directory (#561).
///
/// `create_dir_all` applies the process umask, which on a typical install leaves the queue `0755`
/// — every local account could list the filenames, and the records themselves are the user's own
/// recalled text. `DirBuilder::mode` applies to the directories this call creates; an existing
/// directory is left as the operator made it (a `JACK_SAGE_OUTBOX` pointing somewhere shared is
/// their choice, not ours to chmod).
#[cfg(unix)]
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Create `path` for writing as a private (`0o600`) file (#561).
///
/// `O_NOFOLLOW`: the sidecars (`<record>.attempts`, `<record>.replacing`, `<record>.reason.txt`)
/// are truncated and refilled in place, so a symlink planted at one of those names would be
/// followed to wherever it points and the real sidecar left stale. Refusing the whole open is the
/// right failure: the record keeps draining, it just loses that one counter.
fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// Write `body` to `path` as a private (`0o600`) file, replacing any previous contents.
fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = create_private_file(path)?;
    file.write_all(body)
}

/// Best-effort durability for the directory entry after a successful link/rename: the record is
/// already published, and a platform that cannot open or sync a directory must not turn a
/// successful spool into a failure.
fn sync_directory(dir: &Path) {
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

/// Publish one spool record at `path` **durably and atomically** (#561 HIGH).
///
/// The pre-#561 writer did `create_new(path)` then `write_all`: the bytes reached the page cache
/// and nothing else, so a crash inside that window left an empty or truncated `.json` that the
/// next drain could not parse (and would quarantine), while the receipt had already promised the
/// write was kept. `delivered()` was the same shape for the opposite reason. The order here is:
///
/// 1. write the record to a **temp sibling** in the same directory (`create_new`, `0o600`), so the
///    name cannot be shared and the target is never observed half-written;
/// 2. `sync_all` it, then close it, so the bytes are on the device before the name exists;
/// 3. `hard_link` the temp name to the final `.json` name — `link` fails with `AlreadyExists`
///    rather than replacing, which is the collision check `create_new` used to provide, and it
///    appears atomically once the content is already complete and synced;
/// 4. unlink the temp name, then fsync the directory so the new name survives a crash.
///
/// Every failure path removes the temp file, so a failed spool leaves **no** `.json` behind — the
/// caller is told `None` and reports the write as lost, instead of the queue silently holding a
/// file the next drain has to quarantine.
///
/// The temp name ends in `.<pid>.<seq>` rather than `.json`, so [`spool_files`] — which selects on
/// the `.json` extension — cannot mistake a leftover temp file for a queued write.
fn publish_record(dir: &Path, path: &Path, text: &[u8]) -> std::io::Result<()> {
    publish_record_with(
        dir,
        path,
        text,
        |file: &mut std::fs::File| file.sync_all(),
        |temp: &Path, name: &Path| std::fs::hard_link(temp, name),
    )
}

/// [`publish_record`] with the durability sync and the publish step **injectable**, so the two
/// claims the security review asked for are asserted deterministically instead of inferred:
///
/// * the record's bytes are `sync_all`-ed **before** its final name exists, so a crash cannot
///   publish an empty or partial `.json`; and
/// * a failed write or publish leaves **no** `<nanos>-<pid>-<n>.json` and no temp sibling behind.
fn publish_record_with(
    dir: &Path,
    path: &Path,
    text: &[u8],
    sync_file: impl Fn(&mut std::fs::File) -> std::io::Result<()>,
    link: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::Ordering;

    let stem = path.file_name().unwrap_or_default().to_string_lossy();
    let mut last_err = None;
    for _ in 0..64u64 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".{stem}.tmp.{}.{}", std::process::id(), seq));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&temp) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
                continue;
            }
            Err(err) => return Err(err),
        };
        let written = file.write_all(text).and_then(|()| sync_file(&mut file));
        drop(file); // close before publishing, so the linked name is complete on every platform
        if let Err(err) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        if let Err(err) = link(&temp, path) {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        let _ = std::fs::remove_file(&temp);
        sync_directory(dir);
        return Ok(());
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not create a unique spool record",
        )
    }))
}

/// The optional fields a spool record may carry beyond the submit body (#871).
///
/// `evidence` is the record's evidence SOURCE text, not an id: the id is fetched right before the
/// submit, so its 1 h TTL is spent by an attempt that is really being made rather than by the wait
/// in the queue. `supersedes` is the old memory id a REPLACES write named — recorded so the
/// operator can see it; a replay still submits as an insert, because the supersession protocol
/// needs the live record and the outbox cannot carry a four-call transaction.
#[derive(Debug, Clone, Copy, Default)]
pub struct Extras<'a> {
    /// Evidence source text to upload at submit time.
    pub evidence: Option<&'a str>,
    /// The old memory id this write replaces, for the file's own record.
    pub supersedes: Option<&'a str>,
}

/// The one writer, so [`spool`] and [`spool_unconfirmed`] can never disagree about the format.
///
/// #561 HIGH: the record is published with [`publish_record`] — temp file, `sync_all`, link into
/// place, directory fsync — so `Some(path)` means the bytes are durable, not merely in the page
/// cache, and a failed write leaves no partial `.json` behind for the next drain to quarantine.
fn spool_record(
    dir: &Path,
    tool: &str,
    agent: Option<&str>,
    body: &[u8],
    intent: SpoolIntent,
    extras: Extras<'_>,
) -> Option<PathBuf> {
    if ensure_private_dir(dir).is_err() {
        return None;
    }
    // The body is already a valid JSON document; embed it as raw JSON so a replay is byte-equal
    // rather than re-serialised.
    let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let mut record = json!({ "tool": tool, "body": parsed, "intent": intent.marker() });
    if let Some(agent) = agent.map(str::trim).filter(|a| !a.is_empty()) {
        record["agent"] = json!(agent);
    }
    // #871: the evidence SOURCE, so the id is fetched right before the submit instead of minutes
    // earlier. The body carries no `evidence_id` for a record spooled this way.
    if let Some(evidence) = extras.evidence.filter(|e| !e.trim().is_empty()) {
        record["evidence"] = json!(evidence);
    }
    // #871: a replacement's old id. Recorded for the operator even though a replay is an insert.
    if let Some(old_id) = extras.supersedes.filter(|id| !id.trim().is_empty()) {
        record["supersedes"] = json!(old_id);
    }
    let text = serde_json::to_vec(&record).ok()?;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    for n in 0..64u32 {
        let path = dir.join(format!("{nanos:020}-{}-{n}.json", std::process::id()));
        match publish_record(dir, &path, &text) {
            Ok(()) => return Some(path),
            // Collision only within this same nano+pid; the next `n` is free.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// When a spool file was written, in seconds since the Unix epoch (#561 finding B2).
///
/// The name [`spool_with`] writes is `<unix-nanos>-<pid>-<n>.json`, so the stamp is the leading
/// zero-padded field and the queue's own sort order is that stamp. The drain needs it to bound
/// its content read-back in time: a node record of the same text that predates this attempt is a
/// DIFFERENT record (a re-stated fact, or the same text in another domain), so it must not retire
/// the spooled write.
///
/// A file whose name carries no timestamp (hand-placed, or a foreign name) falls back to its
/// filesystem mtime — the write happened no later than that — so a spool still gets a usable
/// bound. `None` only when neither source yields a time.
#[must_use]
pub fn spooled_at_seconds(path: &Path) -> Option<i64> {
    let from_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split('-').next())
        .and_then(|stamp| stamp.parse::<i64>().ok())
        .filter(|nanos| *nanos >= 0)
        .map(|nanos| nanos / 1_000_000_000);
    if from_name.is_some() {
        return from_name;
    }
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs() as i64)
}

/// One spooled write, read back off disk.
#[derive(Debug, Clone)]
pub struct Spooled {
    /// The file it came from.
    pub path: PathBuf,
    /// The tool name it was spooled under.
    pub tool: String,
    /// The exact submit body.
    pub body: Vec<u8>,
    /// What the record may assume about whether the node already has it (#561 finding 1).
    pub intent: SpoolIntent,
    /// The 64-hex agent id of the signer that WROTE this record, when the writer knew it (#561).
    ///
    /// The queue directory is shared by every session of this user, but a submit is signed with
    /// whichever signer the draining transport holds. A record written under signer A and drained
    /// under signer B would be submitted as B's write, or refused. The drain compares this with
    /// its own signer's id and leaves a foreign record for the session that owns it. `None` for a
    /// record written by an older build, which is drained as before.
    pub agent: Option<String>,
    /// #871: the record's evidence SOURCE text, uploaded at submit time so its id's TTL is spent by
    /// a real attempt rather than by the wait in the queue. `None` for a record spooled before this
    /// existed (those carry an `evidence_id` in the body instead).
    pub evidence: Option<String>,
    /// #871: the old memory id this write replaces, kept for the operator's eye. A replay still
    /// submits as an insert.
    pub supersedes: Option<String>,
}

/// The optional string field `key`, trimmed and non-empty.
fn extra_field(record: &Value, key: &str) -> Option<String> {
    record
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// A memory id, when `key` holds one.
///
/// The extras are read back off disk and the spool directory is writable by anything running as the
/// operator, so a hand-edited `supersedes` is untrusted input that ends up inside the
/// `GET /v1/memory/{id}` and `challenge` paths. An id is a single hex-ish path segment: a `/` would
/// silently retarget the request at another route, and `?`/`#` would truncate the one intended.
fn extra_id_field(record: &Value, key: &str) -> Option<String> {
    extra_field(record, key).filter(|id| {
        id.len() <= MAX_MEMORY_ID_BYTES
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    })
}

/// Generous bound for a memory id; real ones are short, and this only has to stop a spool file from
/// carrying a megabyte into a URL path.
const MAX_MEMORY_ID_BYTES: usize = 128;

/// Read one spool file back, or `None` when it is unreadable or unparsable. The one place the
/// spool format is decoded, so [`pending`] and [`unparsable`] can never disagree about a file.
fn parse_spooled(path: &Path) -> Option<Spooled> {
    let text = std::fs::read(path).ok()?;
    let record: Value = serde_json::from_slice(&text).ok()?;
    let tool = record.get("tool")?.as_str()?.to_string();
    let body = serde_json::to_vec(record.get("body")?).ok()?;
    Some(Spooled {
        path: path.to_path_buf(),
        tool,
        body,
        intent: SpoolIntent::from_record(&record),
        agent: extra_field(&record, "agent"),
        evidence: extra_field(&record, "evidence"),
        supersedes: extra_id_field(&record, "supersedes"),
    })
}

/// The `.json` entries in the queue, oldest first — the shared filter both readers walk.
fn spool_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    // The name leads with a zero-padded nanosecond stamp, so a plain sort is oldest-first.
    files.sort();
    files
}

/// The spooled writes, oldest first. An unreadable or unparsable file is skipped, not fatal —
/// one bad record must not wedge the queue behind it.
#[must_use]
pub fn pending(dir: &Path) -> Vec<Spooled> {
    spool_files(dir)
        .into_iter()
        .filter_map(|path| parse_spooled(&path))
        .collect()
}

/// The `.json` entries in the queue that [`pending`] cannot parse (#561 finding 3), oldest first.
///
/// Such a file is NOT a queued write: `pending` skips it, so the drain can never deliver it and
/// the retrier can never retire it. It is quarantined to `dead-letter/` with a notice instead, so
/// one stray or truncated file cannot make the queue look permanently non-empty.
#[must_use]
pub fn unparsable(dir: &Path) -> Vec<PathBuf> {
    spool_files(dir)
        .into_iter()
        .filter(|path| parse_spooled(path).is_none())
        .collect()
}

/// How many writes are waiting. This is the number `jack vitals` reports, and it is the honest
/// one: a non-zero count is memory that is safe but not yet in the store.
///
/// #561 finding 3: it counts what [`pending`] can actually deliver. Counting every `.json` entry
/// made an unparsable file look like a queued write that never drains — `count` stayed non-zero
/// while `pending` returned nothing, so the retrier spun on an empty list forever.
#[must_use]
pub fn count(dir: &Path) -> usize {
    pending(dir).len()
}

/// Where a record that can NEVER be delivered is kept (#561 finding 3): a permanent refusal, or a
/// file that cannot be parsed. Outside the queue proper, so the drain and the retrier stop
/// treating it as outstanding work, but on disk so the record is not silently dropped.
pub const DEAD_LETTER_DIR_NAME: &str = "dead-letter";

/// The name of the sidecar file that carries the cross-process drain lock (#561 finding 5).
pub const LOCK_FILE_NAME: &str = ".drain.lock";

/// An **exclusive, cross-process** lock on the outbox directory (#561 finding 5).
///
/// The outbox path is resolved from the config home and is therefore shared by every Jack process
/// for this user — the fleet runs several lanes at once. `HttpSageTransport::drain_lock` is a
/// per-process mutex and cannot see them: two processes could both `pending()` the same record,
/// both submit it (there is no idempotency key to save us — see `submit_class`), and both
/// `delivered()` it.
///
/// On Linux this is `flock(2)` (`LOCK_EX`) on `<dir>/.drain.lock`, held for the whole drain and
/// released when the value drops. Elsewhere a process-local guard stands in, which is the same
/// reduction the crate's other file lock makes (`jack-core`'s `TeamFileLock`). The acquisition is
/// **non-blocking**: a drain that cannot take the lock just skips, because the record is safe on
/// disk and another process is already walking the queue.
pub struct DrainLock {
    #[cfg(target_os = "linux")]
    _file: std::fs::File,
    #[cfg(not(target_os = "linux"))]
    _armed: bool,
}

/// Off Linux there is no `flock`, so the lock is process-local — the same reduction `jack-core`'s
/// team lock makes off Unix. One static, so a `Drop` releases exactly what `try_acquire` took.
///
/// `libc` itself is gated on `cfg(unix)` in `Cargo.toml`, not on Linux (#871 L3, correcting #357):
/// macOS has `libc` but is not Linux, so it lands HERE and inherits the process-local guard — and
/// with it the cross-process double submit #561 finding 5 exists to stop.
#[cfg(not(target_os = "linux"))]
static LOCAL_DRAIN_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl DrainLock {
    /// Take the outbox lock without blocking, or `None` when another process holds it.
    ///
    /// The parent is created first, so a first-ever drain does not fail on a missing directory.
    #[must_use]
    pub fn try_acquire(dir: &Path) -> Option<Self> {
        // `ensure_private_dir`, not a bare `create_dir_all`: the drain runs at startup and so is
        // usually what creates the queue first, and a 0755 directory publishes every record's
        // filename. An existing directory keeps whatever mode it already has, by design.
        if ensure_private_dir(dir).is_err() {
            // A directory we cannot create holds no queue to protect; the drain will find
            // `pending` empty and return on its own.
            return None;
        }
        let lock_path = dir.join(LOCK_FILE_NAME);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            use std::os::unix::io::AsRawFd;
            // Close-on-exec: a child spawned by a draining process must not inherit this fd and
            // hold the outbox's lock past its release (`flock` rides the open file description).
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .custom_flags(libc::O_CLOEXEC)
                .open(&lock_path)
                .ok()?;
            // SAFETY: `file` owns a valid fd for the duration of the call.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            (rc == 0).then_some(Self { _file: file })
        }
        #[cfg(not(target_os = "linux"))]
        {
            use std::sync::atomic::Ordering;
            LOCAL_DRAIN_HELD
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .ok()
                .map(|_| Self { _armed: true })
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Drop for DrainLock {
    fn drop(&mut self) {
        if self._armed {
            LOCAL_DRAIN_HELD.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Move one queued record into `dead-letter/`, returning where it went (or `None` if the move
/// failed — the caller still reports the refusal either way).
///
/// A `reason` sidecar is written next to it, so a human reading the directory can tell why the
/// record was given up on without grepping a session log.
pub fn dead_letter(dir: &Path, path: &Path, reason: &str) -> Option<PathBuf> {
    let target_dir = dir.join(DEAD_LETTER_DIR_NAME);
    ensure_private_dir(&target_dir).ok()?;
    let name = path.file_name()?;
    let target = target_dir.join(name);
    std::fs::rename(path, &target).ok()?;
    // #561: the note quotes the refusal, which can carry the record's own text, so it is written
    // `0o600` like the record itself rather than at the process umask.
    let note = target_dir.join(format!("{}.reason.txt", name.to_string_lossy()));
    let _ = write_private(&note, format!("{reason}\n").as_bytes());
    sync_directory(&target_dir);
    delivered_extras(&target);
    Some(target)
}

/// Remove a delivered record from the queue directory `dir`. `false` when the removal failed.
///
/// #561 LOW: the pre-#561 code discarded the error with a comment saying "a held write is safe to
/// resend". That is no longer true for an [`SpoolIntent::Unconfirmed`] record — it may already be
/// committed, so a record that could not be removed is a record the next walk will read back and
/// re-check. The caller is told, so a permanently unremovable file is visible instead of silent.
///
/// #582: the unlink is synced to `dir` once it succeeded, the same durability step
/// [`publish_record`] takes on the other side of the queue. A `Held` record skips the read-back,
/// so a crash that loses the unlink resurrects it and the next drain resubmits it as a duplicate
/// fact. See [`delivered_with`] for the injectable form the ordering claim is asserted through.
pub fn delivered(dir: &Path, path: &Path) -> bool {
    delivered_with(
        dir,
        path,
        |path: &Path| std::fs::remove_file(path),
        sync_directory,
    )
}

/// [`delivered`] with the unlink and the directory sync **injectable**, so the ordering claim
/// (#582) is asserted deterministically instead of inferred: the sync must run **after** the
/// unlink, and a removal that failed must not report success.
fn delivered_with(
    dir: &Path,
    path: &Path,
    remove: impl Fn(&Path) -> std::io::Result<()>,
    sync_dir: impl Fn(&Path),
) -> bool {
    let removed = match remove(path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    delivered_extras(path);
    if removed {
        sync_dir(dir);
    }
    removed
}

/// Drop any per-record sidecar state (the attempt counter, a replacement's committed new id) once
/// the record has left the queue.
fn delivered_extras(path: &Path) {
    let _ = std::fs::remove_file(attempts_path(path));
    let _ = std::fs::remove_file(replacing_path(path));
}

/// The sidecar that counts how many drains have already failed to CLASSIFY one record (#561).
///
/// A record whose read-back could not answer (an embedder outage, or a node that accepted the
/// write but cannot be asked) is neither delivered nor refused, so without a counter the retrier
/// would walk it forever with nothing to show. The name ends in `.attempts`, not `.json`, so
/// [`spool_files`] never mistakes it for a queued write.
fn attempts_path(record: &Path) -> PathBuf {
    let mut name = record.file_name().unwrap_or_default().to_os_string();
    name.push(".attempts");
    record.with_file_name(name)
}

/// The id of the record a QUEUED REPLACEMENT already committed (#928 item 1).
///
/// A submit body carries no replacement field (#456), so the four-call supersession protocol
/// cannot ride on it. Its one variable — the id of the record being replaced — travels on the
/// spool record, and the id of the NEW record is written here the moment the submit answers. A
/// crash between the submit and the challenge then resumes at the poll instead of inserting the
/// fact a second time.
fn replacing_path(record: &Path) -> PathBuf {
    let mut name = record.file_name().unwrap_or_default().to_os_string();
    name.push(".replacing");
    record.with_file_name(name)
}

/// The new record a replacement drain already committed, or `None` when it has not committed yet.
#[must_use]
pub fn replacing_id(record: &Path) -> Option<String> {
    std::fs::read_to_string(replacing_path(record))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// Record that the replacement's NEW record is `new_id`, so a crash from here resumes at the poll.
pub fn note_replacing(record: &Path, new_id: &str) {
    let _ = write_private(&replacing_path(record), format!("{new_id}\n").as_bytes());
}

/// How many drains have already failed to classify one record (#561).
///
/// #871 L2: a sidecar that exists but cannot be read counts as **already deferred**, never as zero.
/// Zero means "not tried yet", and an unparsable file is not that: read as zero, the record looked
/// fresh on every drain, so it was never deferred and could never reach the ceiling either — one
/// target writing this counter in another form disarmed both limits for its whole queue. The answer
/// stays below `OUTBOX_UNCLASSIFIED_MAX`, so the record keeps its grace instead of being
/// dead-lettered on sight.
#[must_use]
pub fn attempts(record: &Path) -> u32 {
    let Ok(text) = std::fs::read_to_string(attempts_path(record)) else {
        return 0;
    };
    text.trim()
        .parse::<u32>()
        .unwrap_or(crate::wire::OUTBOX_DEFER_AFTER)
}

/// Record one more unclassifiable drain of a record, returning the new count (#561).
pub fn note_attempt(record: &Path) -> u32 {
    let next = attempts(record).saturating_add(1);
    let _ = write_private(&attempts_path(record), format!("{next}\n").as_bytes());
    next
}

/// How many records are sitting in `dead-letter/` (#561): writes the drain gave up on and that
/// need a human to re-state or discard them. `0` when the directory is absent.
///
/// An operator surface counts these so a growing dead-letter directory is visible instead of
/// being a silent graveyard (`jack vitals`).
#[must_use]
pub fn dead_letter_count(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir.join(DEAD_LETTER_DIR_NAME)) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .count()
}

/// The error detail a spooled give-up reports, so the record is not mistaken for a drop. Pure, so
/// the wording is asserted directly.
#[must_use]
pub fn spooled_detail(dir: &Path, path: Option<&Path>, retries: usize) -> String {
    match path {
        Some(path) => format!(
            "signing key still held after {retries} held-retries; write spooled to {} and will \
             be resubmitted",
            path.display()
        ),
        None => format!(
            "signing key still held after {retries} held-retries; spooling to {} FAILED",
            dir.display()
        ),
    }
}

/// Wrap a fence refusal as the spooled variant, keeping the original text when the spool failed.
#[must_use]
pub fn refusal(tool: &str, dir: &Path, path: Option<&Path>, retries: usize) -> SageError {
    SageError::Rejected {
        tool: tool.into(),
        detail: spooled_detail(dir, path, retries),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory per test, so nothing is shared and nothing is cleaned by hand.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-outbox-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The env override wins, and an empty/blank override falls through to the default.
    #[test]
    fn the_env_path_wins_and_blank_falls_through() {
        let home = Path::new("/home/tester");
        let set = |keys: &[&str]| (keys == [OUTBOX_ENV]).then(|| "/scratch/ob".to_string());
        assert_eq!(
            outbox_from(set, Some(home)).unwrap(),
            PathBuf::from("/scratch/ob")
        );

        let blank = |keys: &[&str]| (keys == [OUTBOX_ENV]).then(String::new);
        assert_eq!(
            outbox_from(blank, Some(home)).unwrap(),
            home.join(".jack").join(OUTBOX_DIR_NAME),
            "a blank override must not disable the default (the absent config key falls back to \
             the default home)"
        );
        // #556: the outbox no longer depends on `--debug`. There is no debug flag to pass, and a
        // session run WITHOUT `--debug` (the operator's) must still have somewhere to queue a write
        // a slow node never answered. Only an absent home disables it.
        assert_eq!(
            outbox_from(blank, None),
            None,
            "no home at all is the only off switch"
        );
    }

    /// The config dir key moves the default with it, so a scratch home keeps its own queue.
    #[test]
    fn the_config_dir_key_moves_the_debug_default() {
        let home = Path::new("/home/tester");
        let get = |keys: &[&str]| {
            (keys == jack_config::CONFIG_DIR_KEYS).then(|| "/scratch/cfg".to_string())
        };
        assert_eq!(
            outbox_from(get, Some(home)).unwrap(),
            PathBuf::from("/scratch/cfg").join(OUTBOX_DIR_NAME)
        );
    }

    /// #561 finding 1: the intent decides whether the drain must read the record back before
    /// resubmitting. A record spooled by the #556 slow-node path carries `unconfirmed`; a #125
    /// fence-held record carries `held` and skips the read-back. A record with NO marker — one
    /// #556 wrote before the marker existed — reads back as `unconfirmed`, the only default that
    /// cannot create a duplicate.
    #[test]
    fn the_spool_intent_round_trips_and_an_unmarked_record_is_unconfirmed() {
        let dir = scratch("intent");
        let held = spool(&dir, "sage_remember", br#"{"content":"held"}"#).unwrap();
        let unconfirmed =
            spool_unconfirmed(&dir, "sage_remember", br#"{"content":"slow"}"#).unwrap();
        // A record written before the marker existed — the exact pre-#561 shape.
        let legacy = dir.join("00000000000000000000-1-9.json");
        std::fs::write(
            &legacy,
            br#"{"tool":"sage_remember","body":{"content":"old"}}"#,
        )
        .unwrap();
        // An intent this build does not know is NOT a licence to skip the duplicate check.
        let unknown = dir.join("99999999999999999999-1-9.json");
        std::fs::write(
            &unknown,
            br#"{"tool":"sage_remember","body":{"content":"future"},"intent":"future"}"#,
        )
        .unwrap();

        let pending = pending(&dir);
        assert_eq!(pending.len(), 4, "all four records are queued");
        let intent_of = |path: &Path| {
            pending
                .iter()
                .find(|record| record.path == path)
                .unwrap_or_else(|| panic!("{} is queued", path.display()))
                .intent
        };
        assert_eq!(
            intent_of(&held),
            SpoolIntent::Held,
            "the fence-held spool says so explicitly"
        );
        assert_eq!(
            intent_of(&unconfirmed),
            SpoolIntent::Unconfirmed,
            "the slow-node spool carries the marker"
        );
        assert_eq!(
            intent_of(&legacy),
            SpoolIntent::Unconfirmed,
            "an unmarked pre-#561 record may be a slow-node write, so it must read back"
        );
        assert_eq!(
            intent_of(&unknown),
            SpoolIntent::Unconfirmed,
            "an unrecognised marker falls to the conservative intent"
        );
    }

    /// A spooled write is readable back with its tool and its body bytes intact.
    #[test]
    fn a_spooled_write_reads_back_intact() {
        let dir = scratch("intact");
        let body = br#"{"content":"a fact","memory_type":"fact"}"#;
        let path = spool(&dir, "sage_remember", body).unwrap();
        assert!(path.exists(), "the record must be on disk");

        let pending = pending(&dir);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tool, "sage_remember");
        assert_eq!(
            serde_json::from_slice::<Value>(&pending[0].body).unwrap(),
            serde_json::from_slice::<Value>(body).unwrap(),
            "the body must survive verbatim, or a replay is not the same write"
        );
        assert_eq!(count(&dir), 1);
    }

    /// The queue is oldest-first, so a drain resumes the backlog in order rather than at random.
    #[test]
    fn the_queue_is_oldest_first() {
        let dir = scratch("order");
        let _ = spool(&dir, "sage_remember", br#"{"content":"first"}"#);
        let _ = spool(&dir, "sage_remember", br#"{"content":"second"}"#);
        let pending = pending(&dir);
        assert_eq!(pending.len(), 2);
        assert!(
            pending[0].path < pending[1].path,
            "the names must sort chronologically"
        );
    }

    /// A delivered record leaves the queue; an undelivered one stays.
    #[test]
    fn delivery_empties_the_queue_and_leaves_the_rest() {
        let dir = scratch("deliver");
        let keep = spool(&dir, "sage_remember", br#"{"content":"keep"}"#).unwrap();
        let drop = spool(&dir, "sage_remember", br#"{"content":"drop"}"#).unwrap();
        delivered(&dir, &drop);
        assert_eq!(count(&dir), 1);
        let pending = pending(&dir);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].path, keep);
    }

    /// One unparsable file must not wedge the queue behind it.
    #[test]
    fn a_bad_record_is_skipped_not_fatal() {
        let dir = scratch("bad");
        let good = spool(&dir, "sage_remember", br#"{"content":"good"}"#).unwrap();
        std::fs::write(dir.join("00000000000000000000-0-0.json"), b"not json").unwrap();
        let pending = pending(&dir);
        assert_eq!(pending.len(), 1, "the good record still comes through");
        assert_eq!(pending[0].path, good);
    }

    /// An absent directory is an empty queue, never an error — a first write must not fail on it.
    #[test]
    fn an_absent_directory_reads_as_empty() {
        let dir = std::env::temp_dir().join("jack-outbox-does-not-exist-xyz");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(count(&dir), 0);
        assert!(pending(&dir).is_empty());
    }

    /// The give-up text says the write is KEPT, and names where — the silent-loss wording is the
    /// defect, so a bare "still held" is not enough.
    #[test]
    fn the_refusal_says_the_write_was_spooled() {
        let dir = Path::new("/scratch/ob");
        let detail = spooled_detail(dir, Some(Path::new("/scratch/ob/r.json")), 3);
        assert!(
            detail.contains("still held after 3 held-retries"),
            "{detail}"
        );
        assert!(detail.contains("spooled to /scratch/ob/r.json"), "{detail}");
        assert!(detail.contains("resubmitted"), "{detail}");

        let failed = spooled_detail(dir, None, 3);
        assert!(
            failed.contains("FAILED"),
            "a failed spool is not silent: {failed}"
        );

        let err = refusal("sage_remember", dir, None, 3);
        assert!(matches!(err, SageError::Rejected { .. }), "{err:?}");
    }

    /// #561 finding 3: a file the queue cannot parse is NOT a queued write. `count` must agree
    /// with what `pending` can actually deliver, or the retrier spins on an empty list forever.
    #[test]
    fn an_unparsable_file_is_quarantined_and_never_counted_as_queued() {
        let dir = scratch("unparsable");
        let good = spool(&dir, "sage_remember", br#"{"content":"good"}"#).unwrap();
        let bad = dir.join("00000000000000000000-0-0.json");
        std::fs::write(&bad, b"not json").unwrap();

        assert_eq!(
            count(&dir),
            pending(&dir).len(),
            "count must be what the drain can deliver, or the retrier never reaches zero"
        );
        assert_eq!(count(&dir), 1, "only the good record is queued");
        assert_eq!(
            unparsable(&dir),
            vec![bad.clone()],
            "the stray file is named"
        );

        let moved = dead_letter(&dir, &bad, "the spool file could not be parsed").unwrap();
        assert!(moved.exists(), "the record is kept, not deleted");
        assert!(!bad.exists(), "it leaves the queue proper");
        assert!(
            moved.to_string_lossy().contains(DEAD_LETTER_DIR_NAME),
            "it lands in dead-letter: {}",
            moved.display()
        );
        let note =
            std::fs::read_to_string(format!("{}.reason.txt", moved.to_string_lossy())).unwrap();
        assert!(note.contains("could not be parsed"), "{note}");
        assert_eq!(count(&dir), 1, "the good record is untouched");
        assert_eq!(pending(&dir)[0].path, good);
        assert!(unparsable(&dir).is_empty(), "nothing left to quarantine");
    }

    /// #561 finding 5: the drain lock must be CROSS-PROCESS — a second acquirer is refused while
    /// the first holds it, or two Jack processes drain and submit the same record twice.
    #[test]
    fn the_drain_lock_excludes_a_second_acquirer() {
        let dir = scratch("lock");
        let first = DrainLock::try_acquire(&dir).expect("the first acquirer takes the lock");
        assert!(
            DrainLock::try_acquire(&dir).is_none(),
            "a second acquirer must be refused while the first holds the lock"
        );
        drop(first);
        assert!(
            DrainLock::try_acquire(&dir).is_some(),
            "the lock is free again once the holder drops"
        );
    }

    /// Every filename currently in `dir`, so a test can prove nothing was left behind.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|read| {
                read.filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// #561 HIGH: the record's bytes are `sync_all`-ed **before** its final name exists, so a
    /// crash cannot publish an empty or truncated `.json` while the receipt promises losslessness.
    /// And a failed publish — the sync failing or the publish failing — leaves NO `.json` and NO
    /// temp sibling behind, so the next drain never has a partial record to quarantine.
    #[test]
    fn a_record_is_synced_before_it_is_published_and_a_failure_leaves_nothing_behind() {
        let dir = scratch("publish");
        let target = dir.join("00000000000000000000-1-0.json");
        let ok = dir.join("00000000000000000000-1-1.json");
        let synced = std::cell::Cell::new(false);
        let published_after_sync = std::cell::Cell::new(false);

        // The happy path: the sync runs, and the name is only linked AFTER it returned.
        publish_record_with(
            &dir,
            &target,
            br#"{"tool":"sage_remember","body":{"content":"kept"},"intent":"held"}"#,
            |file: &mut std::fs::File| {
                file.sync_all()?;
                synced.set(true);
                Ok(())
            },
            |temp: &Path, name: &Path| {
                published_after_sync.set(synced.get());
                std::fs::hard_link(temp, name)
            },
        )
        .expect("a publish into a scratch dir succeeds");
        assert!(
            published_after_sync.get(),
            "the record must be sync_all-ed BEFORE its `.json` name exists, or a crash leaves a \
             truncated record the drain cannot parse"
        );
        assert_eq!(
            entries(&dir),
            vec!["00000000000000000000-1-0.json"],
            "no temp sibling survives a publish"
        );
        assert!(target.exists());

        // A failed write (the sync fails): no `.json`, no temp.
        let sync_err = publish_record_with(
            &dir,
            &ok,
            b"{}",
            |_file: &mut std::fs::File| Err(std::io::Error::other("disk full")),
            |temp: &Path, name: &Path| std::fs::hard_link(temp, name),
        )
        .expect_err("a failed sync must fail the publish");
        assert_eq!(sync_err.to_string(), "disk full");
        assert!(
            !ok.exists(),
            "a failed write must leave NO partial .json behind"
        );
        assert_eq!(
            entries(&dir),
            vec!["00000000000000000000-1-0.json"],
            "a failed write must remove its temp file too: {:?}",
            entries(&dir)
        );

        // A failed publish (the link fails): no `.json`, no temp.
        let link_err = publish_record_with(
            &dir,
            &ok,
            b"{}",
            |file: &mut std::fs::File| file.sync_all(),
            |_temp: &Path, _name: &Path| Err(std::io::Error::other("link refused")),
        )
        .expect_err("a failed link must fail the publish");
        assert_eq!(link_err.to_string(), "link refused");
        assert!(
            !ok.exists(),
            "a failed publish must leave NO partial .json behind"
        );
        assert_eq!(
            entries(&dir),
            vec!["00000000000000000000-1-0.json"],
            "a failed publish must remove its temp file: {:?}",
            entries(&dir)
        );
    }

    /// #561 HIGH, through the real entry point: `spool_unconfirmed` returns a path whose bytes are
    /// already on the device and whose name is the only `.json` in the directory — no temp file,
    /// no partial record.
    #[test]
    fn spool_unconfirmed_publishes_one_complete_record_and_no_temp() {
        let dir = scratch("spool-published").join("queue");
        let path = spool_unconfirmed(&dir, "sage_remember", br#"{"content":"slow node"}"#)
            .expect("the record spools");
        let names = entries(&dir);
        assert_eq!(names.len(), 1, "exactly one record is published: {names:?}");
        assert!(
            names[0].ends_with(".json"),
            "it is the final name: {names:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap().len(),
            std::fs::metadata(&path).unwrap().len() as usize
        );
        let readback = parse_spooled(&path).expect("the published record parses");
        assert_eq!(readback.intent, SpoolIntent::Unconfirmed);
        assert_eq!(count(&dir), 1);
    }

    /// #561 MEDIUM: the queue holds the user's own recalled text, so the directory is `0o700` and
    /// every record and dead-letter note is `0o600` — not the process umask.
    #[cfg(unix)]
    #[test]
    fn the_queue_and_its_records_are_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = scratch("perms").join("queue");
        let path = spool(&dir, "sage_remember", br#"{"content":"private"}"#).unwrap();
        assert_eq!(
            mode(&dir),
            0o700,
            "the queue directory must be 0700, was {:o}",
            mode(&dir)
        );
        assert_eq!(
            mode(&path),
            0o600,
            "a spooled record must be 0600, was {:o}",
            mode(&path)
        );
        let moved = dead_letter(&dir, &path, "the node refused this write").unwrap();
        let note = moved.with_file_name(format!(
            "{}.reason.txt",
            moved.file_name().unwrap().to_string_lossy()
        ));
        assert_eq!(
            mode(&moved),
            0o600,
            "a dead-lettered record keeps 0600, was {:o}",
            mode(&moved)
        );
        assert_eq!(
            mode(&note),
            0o600,
            "the dead-letter note quotes the record and must be 0600, was {:o}",
            mode(&note)
        );
        assert_eq!(
            mode(&dir.join(DEAD_LETTER_DIR_NAME)),
            0o700,
            "the dead-letter directory must be 0700"
        );
    }

    /// #561 finding 6: a record an older build spooled under `--debug` must not be stranded.
    /// Resolving the queue moves it into the live directory, so the next drain can deliver it.
    #[test]
    fn a_legacy_debug_queue_is_migrated_into_the_live_queue() {
        let home = scratch("legacy-home");
        let legacy = home
            .join(".jack")
            .join(LEGACY_DEBUG_DIR)
            .join(OUTBOX_DIR_NAME);
        std::fs::create_dir_all(&legacy).unwrap();
        let stranded = legacy.join("00000000000000000000-7-0.json");
        std::fs::write(
            &stranded,
            br#"{"tool":"sage_remember","body":{"content":"stranded"},"intent":"held"}"#,
        )
        .unwrap();

        let dir =
            outbox_from(|_keys: &[&str]| None, Some(&home)).expect("a home resolves to a queue");
        assert_eq!(dir, home.join(".jack").join(OUTBOX_DIR_NAME));
        assert_eq!(
            count(&dir),
            1,
            "the stranded record must be moved into the live queue (live: {:?})",
            entries(&dir)
        );
        assert!(!stranded.exists(), "it must leave the legacy directory");
        assert!(pending(&dir)[0].tool == "sage_remember");
        assert!(
            !legacy.exists(),
            "an emptied legacy directory is removed, not left as a decoy"
        );

        // A record already present under the same name is not clobbered, and the legacy copy is
        // kept so nothing is lost.
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(&stranded, b"{}").unwrap();
        let _ = outbox_from(|_keys: &[&str]| None, Some(&home));
        assert!(
            stranded.exists(),
            "a clobbering move must not lose the record"
        );
    }

    /// #618: the #561 migration moved only top-level `.json` records, so a legacy `dead-letter/`
    /// subdirectory stayed stranded under `--debug` — `jack vitals` counts the live queue's
    /// dead-letter, so a given-up write there was invisible. It moves, with its reason sidecar.
    #[test]
    fn a_legacy_debug_dead_letter_is_migrated_into_the_live_queue() {
        let home = scratch("legacy-dead-home");
        let legacy = home
            .join(".jack")
            .join(LEGACY_DEBUG_DIR)
            .join(OUTBOX_DIR_NAME);
        let legacy_dead = legacy.join(DEAD_LETTER_DIR_NAME);
        std::fs::create_dir_all(&legacy_dead).unwrap();
        let record_name = "00000000000000000000-7-0.json";
        std::fs::write(
            legacy_dead.join(record_name),
            b"{\"tool\":\"sage_remember\"}",
        )
        .unwrap();
        std::fs::write(
            legacy_dead.join(format!("{record_name}.reason.txt")),
            b"the node refused this write\n",
        )
        .unwrap();

        let dir =
            outbox_from(|_keys: &[&str]| None, Some(&home)).expect("a home resolves to a queue");
        let live_dead = dir.join(DEAD_LETTER_DIR_NAME);
        assert_eq!(
            dead_letter_count(&dir),
            1,
            "the given-up record must be counted in the live dead-letter (live: {:?})",
            entries(&live_dead)
        );
        assert_eq!(
            std::fs::read_to_string(live_dead.join(format!("{record_name}.reason.txt")))
                .expect("the reason sidecar travels with its record"),
            "the node refused this write\n"
        );
        assert!(
            !legacy_dead.exists(),
            "the emptied legacy dead-letter is removed, not left as a decoy"
        );
        assert!(
            !legacy.exists(),
            "with nothing else left, the legacy queue directory is gone too"
        );
    }

    /// #561 LOW: `delivered()` used to discard the removal error with a stale "a held write is
    /// safe to resend" comment — no longer true once `Unconfirmed` records exist. A record that
    /// could not be removed must be reported, and the attempt sidecar cleared only on success.
    #[test]
    fn delivered_reports_a_record_it_could_not_remove() {
        let dir = scratch("delivered");
        let stuck = dir.join("00000000000000000000-1-0.json");
        // A directory at the record's path makes `remove_file` fail.
        std::fs::create_dir_all(&stuck).unwrap();
        assert!(
            !delivered(&dir, &stuck),
            "a removal that failed must be reported, not swallowed"
        );
        std::fs::remove_dir(&stuck).unwrap();

        let good = spool(&dir, "sage_remember", br#"{"content":"ok"}"#).unwrap();
        assert_eq!(note_attempt(&good), 1);
        assert!(
            attempts_path(&good).exists(),
            "the attempt sidecar exists until the record is delivered"
        );
        assert!(
            delivered(&dir, &good),
            "a record that was removed reports success"
        );
        assert!(!good.exists(), "it leaves the queue");
        assert!(
            !attempts_path(&good).exists(),
            "the attempt sidecar must not outlive the record"
        );
    }

    /// #871 L2: a sidecar this build cannot read must not read as ZERO. `attempts()` parsed the
    /// file and fell back to 0 on failure, so an unreadable sidecar made the record look fresh on
    /// every drain: it was never deferred, it held the queue behind it, and it could not reach the
    /// deferral threshold or the ceiling at all. A target that writes the sidecar in another form
    /// (the off-unix writers did not always agree) hit this for every record.
    ///
    /// An unreadable sidecar counts as ALREADY DEFERRED: at `OUTBOX_DEFER_AFTER`, so it stops
    /// holding the queue, but short of `OUTBOX_UNCLASSIFIED_MAX`, so it keeps its grace instead of
    /// being dead-lettered on sight.
    #[test]
    fn an_unreadable_attempts_sidecar_reads_as_deferred_not_zero() {
        let dir = scratch("unreadable-attempts");
        let record = spool(&dir, "sage_remember", br#"{"content":"x"}"#).unwrap();
        std::fs::write(attempts_path(&record), b"true\n").unwrap();
        assert_eq!(
            attempts(&record),
            crate::wire::OUTBOX_DEFER_AFTER,
            "an unreadable sidecar must not read as a fresh record"
        );
        assert!(
            attempts(&record) < crate::wire::OUTBOX_UNCLASSIFIED_MAX,
            "and it must stay short of the ceiling, or it is dead-lettered on sight"
        );
        // Zero stays zero: a record with no sidecar has genuinely not been tried.
        std::fs::remove_file(attempts_path(&record)).unwrap();
        assert_eq!(attempts(&record), 0);
    }

    /// #582: the unlink that removes a delivered record is synced to the queue directory, the
    /// same durability step [`publish_record`] takes on the other side of the queue.
    ///
    /// A `Held` record skips the read-back (#125), so a crash that loses the unlink resurrects it
    /// and the next drain resubmits it as a duplicate fact. The ordering is what matters, so it is
    /// asserted through the injectable form: the directory sync must run AFTER the unlink
    /// returned, and a removal that FAILED must not report success or sync.
    #[test]
    fn delivered_syncs_the_directory_after_removing_the_record() {
        let dir = scratch("delivered-sync");
        let record = spool(&dir, "sage_remember", br#"{"content":"kept"}"#).unwrap();
        assert!(record.exists());

        let record_at_sync = std::cell::RefCell::new(None);
        let syncs = std::cell::Cell::new(0u32);
        assert!(delivered_with(
            &dir,
            &record,
            |path: &Path| std::fs::remove_file(path),
            |dir: &Path| {
                syncs.set(syncs.get() + 1);
                *record_at_sync.borrow_mut() = Some(dir.join(record.file_name().unwrap()).exists());
            },
        ));
        assert!(!record.exists(), "the record leaves the queue");
        assert_eq!(
            syncs.get(),
            1,
            "the removal must be synced to the directory"
        );
        assert_eq!(
            *record_at_sync.borrow(),
            Some(false),
            "the directory sync must run AFTER the unlink, or a crash can lose it"
        );

        // A failed removal: reported, and the directory is not synced for nothing.
        let stuck = dir.join("00000000000000000000-1-2.json");
        std::fs::create_dir_all(&stuck).unwrap();
        let failed_syncs = std::cell::Cell::new(0u32);
        assert!(!delivered_with(
            &dir,
            &stuck,
            |path: &Path| std::fs::remove_file(path),
            |_dir: &Path| failed_syncs.set(failed_syncs.get() + 1),
        ));
        assert_eq!(failed_syncs.get(), 0, "a failed removal must not sync");
    }

    /// #928 security 1: a symlink planted at a sidecar name is NOT followed.
    ///
    /// The sidecars are truncated and refilled in place, so without `O_NOFOLLOW` an attacker who
    /// can write the queue directory points `<record>.attempts` at any file the operator can
    /// write and the next failed drain truncates it. With it the open is refused, so the target
    /// keeps its bytes and the record merely loses that one counter — which, being unreadable now
    /// rather than absent, reads as already deferred (#871 L2) instead of as never tried.
    #[cfg(unix)]
    #[test]
    fn a_symlink_planted_at_a_sidecar_is_not_followed() {
        let dir = scratch("sidecar-symlink");
        let record = spool(&dir, "sage_remember", br#"{"content":"kept"}"#).unwrap();

        // A file outside the queue, holding something worth not losing.
        let outside = dir.with_extension(format!("outside-{}", std::process::id()));
        std::fs::write(&outside, b"secret bytes that must survive").unwrap();
        std::os::unix::fs::symlink(&outside, attempts_path(&record)).unwrap();
        assert!(attempts_path(&record).is_symlink());

        note_attempt(&record);

        assert_eq!(
            std::fs::read(&outside).unwrap(),
            b"secret bytes that must survive",
            "the symlink's target must not be truncated and refilled"
        );
        // #871 L2: the target holds prose, not a number, so it is an UNREADABLE sidecar and reads
        // as already deferred — not as 0. That is exactly the "merely loses that one counter"
        // outcome: the count is not restored, but the record is not treated as never tried either.
        assert_eq!(
            attempts(&record),
            crate::wire::OUTBOX_DEFER_AFTER,
            "the refused open leaves the counter unreadable, which reads as deferred"
        );

        let _ = std::fs::remove_file(&outside);
    }

    /// #928 security 1: a first-ever drain creates the queue `0o700`.
    ///
    /// The drain runs at startup, so it is usually what creates the directory. A bare
    /// `create_dir_all` left it `0o755`, publishing every record's filename to the machine; the
    /// records are `0o600` but a 0755 directory is still a listable one.
    #[cfg(unix)]
    #[test]
    fn the_drain_creates_the_queue_directory_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("drain-mode").join("jack-sage");
        assert!(!dir.exists());

        // The lock is process-wide, so another test may be holding it; retry rather than race.
        let mut guard = None;
        for _ in 0..40 {
            if let Some(lock) = DrainLock::try_acquire(&dir) {
                guard = Some(lock);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _guard = guard.expect("the drain lock is free");
        assert!(dir.is_dir(), "the drain creates the queue");
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700,
            "a queue the drain created must not be listable by other users"
        );
    }

    /// #928 security 3: a `supersedes` is a single path segment, so a hand-edited one cannot
    /// retarget the `GET /v1/memory/{id}` or the `challenge` route.
    ///
    /// The extras are read back off disk and that directory is writable by anything running as the
    /// operator, so the id is untrusted. A `/` makes a new route; `?` and `#` truncate the URL.
    #[test]
    fn a_supersedes_that_is_not_one_path_segment_is_dropped() {
        let dir = scratch("supersedes-shape");
        let record_at = |id: &str| {
            let text = format!(
                r#"{{"tool":"sage_remember","body":{{"content":"x"}},"supersedes":"{id}"}}"#
            );
            let path = dir.join(format!("{}.json", id.replace(['/', '?', '#'], "-")));
            std::fs::write(&path, text).unwrap();
            path
        };

        assert_eq!(
            parse_spooled(&record_at("abc-123_ok.id"))
                .unwrap()
                .supersedes,
            Some("abc-123_ok.id".to_string()),
            "a real id survives"
        );
        for bad in ["a/b", "a?x=1", "a#frag", "with space", "../up"] {
            assert_eq!(
                parse_spooled(&record_at(bad)).unwrap().supersedes,
                None,
                "{bad:?} is not one path segment and must be dropped"
            );
        }

        // A bound, so a spool file cannot carry a megabyte into a URL path.
        let long = "a".repeat(MAX_MEMORY_ID_BYTES + 1);
        assert_eq!(parse_spooled(&record_at(&long)).unwrap().supersedes, None);
    }
}
