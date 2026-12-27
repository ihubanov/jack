//! #610 Stage 1 (RFC #609 §5) — claiming a subtask: the CAS, the lease, and the recovery sweep.
//!
//! ## Why a directory of files and not a database
//!
//! The claim needs exactly one atomic primitive: *set this subtask to `running` unless someone
//! already did*. `OpenOptions::new().create_new(true)` **is** that primitive — the kernel refuses
//! the second creator, so exactly one worker wins, with no lock manager, no daemon and no new
//! dependency. The same exclusive-create idiom already carries this weight in the tree, at
//! `crate::team`'s membership write and `jack-cli`'s trust store. `File::try_lock` is deliberately
//! not used: it is Rust 1.89 and the workspace MSRV is 1.86.
//!
//! ## The clock that decides expiry is the STORE's
//!
//! A worker whose clock runs fast would otherwise be able to expire a live peer's lease, and one
//! running slow could hold a dead claim for ever. So expiry is never computed from the worker's
//! own reading: [`Claims::claim`] is handed the store's `now_ms` and derives `expires_at` from it,
//! and [`Claims::sweep`] compares against the same store clock. Nothing in this module reads the
//! system clock at all — the caller passes it, which is what makes the skew case testable rather
//! than a matter of timing.
//!
//! ## Retry classes (§5)
//!
//! A claim that ends without producing evidence ends in one of two states, and they are not
//! interchangeable: a **transient** failure (provider or model error — the work may succeed on a
//! retry) releases the claim and returns the subtask to [`NodeState::Open`], while a **hard tool
//! failure** (the command is wrong, not unlucky) moves it to [`NodeState::Exhausted`] so the
//! planner does not retry it for ever. [`retry_state_for`] is the one place that decides which.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use super::NodeState;

/// How long a claim stays valid without a heartbeat, in milliseconds (§5 suggests ~90 s).
pub const DEFAULT_LEASE_MS: u64 = 90_000;

/// How often a holder should heartbeat, in milliseconds (§5 suggests ~15 s).
pub const DEFAULT_HEARTBEAT_MS: u64 = 15_000;

/// Hands out the per-process sequence that keeps two claims taken in the same millisecond distinct.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// One worker's hold on one subtask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    /// Who holds it. Compared before a release or heartbeat is honoured, so a worker that lost its
    /// lease to the sweep cannot come back and clobber the peer that took over.
    pub token: String,
    /// The holder's process id — for an operator reading the directory, never for correctness.
    pub pid: u32,
    /// When the claim expires, on the **store's** clock.
    pub expires_at_ms: u64,
}

impl Lease {
    /// Whether this lease has expired at the store's time `now_ms`.
    #[must_use]
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }

    /// Render the lease as the JSON object one claim file holds.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({"token": self.token, "pid": self.pid, "expires_at_ms": self.expires_at_ms})
    }

    /// Parse a claim file.
    ///
    /// # Errors
    ///
    /// [`ClaimError::Malformed`] when a required field is absent or unparsable.
    pub fn from_value(v: &Value) -> Result<Self, ClaimError> {
        let malformed = |why: &str| ClaimError::Malformed(why.to_string());
        Ok(Self {
            token: v
                .get("token")
                .and_then(Value::as_str)
                .ok_or_else(|| malformed("no `token`"))?
                .to_string(),
            pid: u32::try_from(
                v.get("pid")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed("no `pid`"))?,
            )
            .map_err(|_| malformed("`pid` out of range"))?,
            expires_at_ms: v
                .get("expires_at_ms")
                .and_then(Value::as_u64)
                .ok_or_else(|| malformed("no `expires_at_ms`"))?,
        })
    }
}

/// What a claim operation can fail with.
#[derive(Debug)]
pub enum ClaimError {
    /// Someone else already holds the subtask — the CAS lost, which is ordinary, not a fault.
    AlreadyClaimed {
        /// The id that was already taken.
        subtask: String,
        /// The holder, when its file could be read.
        holder: Option<Lease>,
    },
    /// A release or heartbeat named a token that does not hold the subtask.
    NotHolder {
        /// The subtask.
        subtask: String,
        /// The token that was offered.
        token: String,
    },
    /// No claim file exists for a subtask the caller expected to be held.
    NotClaimed(String),
    /// A claim file could not be read as a lease.
    Malformed(String),
    /// A claim file could not be created, read, replaced or removed.
    Io(io::Error),
}

impl std::fmt::Display for ClaimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyClaimed { subtask, holder } => match holder {
                Some(lease) => write!(
                    f,
                    "`{subtask}` is already claimed by {} until {}",
                    lease.token, lease.expires_at_ms
                ),
                None => write!(f, "`{subtask}` is already claimed"),
            },
            Self::NotHolder { subtask, token } => {
                write!(f, "`{token}` does not hold `{subtask}`")
            }
            Self::NotClaimed(subtask) => write!(f, "`{subtask}` is not claimed"),
            Self::Malformed(why) => write!(f, "malformed claim file: {why}"),
            Self::Io(err) => write!(f, "claim file: {err}"),
        }
    }
}

impl std::error::Error for ClaimError {}

impl From<io::Error> for ClaimError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// The directory of claim files beside a session's journal — one file per **running** subtask.
#[derive(Debug, Clone)]
pub struct Claims {
    dir: PathBuf,
}

impl Claims {
    /// Claims stored in `dir` (nothing is created until the first [`Self::claim`]).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Where the claim files live.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The path of one subtask's claim file.
    ///
    /// The id comes from model output, so it is **encoded**, never interpolated: a subtask named
    /// `../../etc/x` must not be able to choose a path outside this directory, and `/` must not
    /// silently become a subdirectory. Every byte outside `[A-Za-z0-9._-]` becomes `%XX`, and a
    /// dot is kept verbatim only when it sits between two non-dots. Escaping only a *leading* dot
    /// was not enough: in `../../x` the second dot paired with the third byte's dot and a `..`
    /// survived as a name. Requiring both neighbours also rules out a `..` formed at the ends —
    /// a leading dot against the `.json` suffix, or a trailing one against it — so no encoded
    /// name can contain one, for any input.
    #[must_use]
    pub fn path_for(&self, subtask: &str) -> PathBuf {
        let mut name = String::with_capacity(subtask.len());
        let bytes = subtask.as_bytes();
        for (i, byte) in bytes.iter().copied().enumerate() {
            let interior = i > 0 && i + 1 < bytes.len();
            let spans_dot = interior && bytes[i - 1] != b'.' && bytes[i + 1] != b'.';
            let safe = byte.is_ascii_alphanumeric()
                || byte == b'_'
                || byte == b'-'
                || (byte == b'.' && spans_dot);
            if safe {
                name.push(char::from(byte));
            } else {
                name.push_str(&format!("%{byte:02X}"));
            }
        }
        self.dir.join(format!("{name}.json"))
    }

    /// Try to take `subtask`, atomically.
    ///
    /// `now_ms` is the **store's** clock and `expires_at` is derived from it, so a worker with a
    /// skewed clock can neither expire a peer's live lease nor strand its own.
    ///
    /// # Errors
    ///
    /// [`ClaimError::AlreadyClaimed`] when another worker won the CAS — including when its lease
    /// has already expired, because reclaiming an expired lease is [`Self::sweep`]'s job, and a
    /// subtask that vanishes mid-run is exactly what the sweep is for.
    pub fn claim(&self, subtask: &str, now_ms: u64, lease_ms: u64) -> Result<Lease, ClaimError> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path_for(subtask);
        let lease = Lease {
            token: new_token(now_ms),
            pid: std::process::id(),
            expires_at_ms: now_ms.saturating_add(lease_ms),
        };

        // The CAS. `create_new` fails with `AlreadyExists` for every caller but the first, which is
        // the whole point: the winner is decided by the kernel, not by a read-then-write race.
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(ClaimError::AlreadyClaimed {
                    subtask: subtask.to_string(),
                    holder: self.read_lease(&path).ok(),
                });
            }
            Err(err) => return Err(err.into()),
        };
        let mut line = serde_json::to_string(&lease.to_value()).map_err(io::Error::other)?;
        line.push('\n');
        file.write_all(line.as_bytes())?;
        file.flush()?;
        file.sync_data()?;
        Ok(lease)
    }

    /// The current holder of `subtask`, if any.
    ///
    /// # Errors
    ///
    /// [`ClaimError::Malformed`] when the file exists but cannot be read as a lease, and
    /// [`ClaimError::Io`] on any other read failure.
    pub fn holder(&self, subtask: &str) -> Result<Option<Lease>, ClaimError> {
        match self.read_lease(&self.path_for(subtask)) {
            Ok(lease) => Ok(Some(lease)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Whether `token` is still the holder of `subtask` — the check a worker makes before it writes
    /// an observation, so a lease lost to the sweep cannot resurrect a dead worker's result.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::holder`] returns.
    pub fn holds(&self, subtask: &str, token: &str) -> Result<bool, ClaimError> {
        Ok(self
            .holder(subtask)?
            .is_some_and(|lease| lease.token == token))
    }

    /// Extend a held lease to `now_ms + lease_ms`.
    ///
    /// `now_ms` is again the store's clock: heartbeating with the worker's own reading would let a
    /// fast clock hold a subtask for ever.
    ///
    /// A lease that has **already lapsed** at `now_ms` is refused rather than renewed. Only
    /// [`Self::sweep`] may reclaim an expired lease, and a holder that could extend one after it
    /// expired would be undoing that decision: the sweep removes the file and the renewal's
    /// `rename` creates it again, so the row would end up held by a worker whose lease the store
    /// had already given away. Refusing here keeps "who may reclaim" in one place.
    ///
    /// # Errors
    ///
    /// [`ClaimError::NotHolder`] when `token` no longer holds it **or the lease has expired**, and
    /// [`ClaimError::NotClaimed`] when there is no claim file at all.
    pub fn heartbeat(
        &self,
        subtask: &str,
        token: &str,
        now_ms: u64,
        lease_ms: u64,
    ) -> Result<Lease, ClaimError> {
        let path = self.path_for(subtask);
        let current = match self.read_lease(&path) {
            Ok(lease) => lease,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(ClaimError::NotClaimed(subtask.to_string()));
            }
            Err(err) => return Err(err.into()),
        };
        if current.token != token || current.is_expired(now_ms) {
            return Err(ClaimError::NotHolder {
                subtask: subtask.to_string(),
                token: token.to_string(),
            });
        }
        let renewed = Lease {
            expires_at_ms: now_ms.saturating_add(lease_ms),
            ..current
        };
        self.replace(&path, &renewed)?;
        Ok(renewed)
    }

    /// Give up `subtask`, but only if `token` still holds it.
    ///
    /// # Errors
    ///
    /// [`ClaimError::NotHolder`] when the token has already lost it (the sweep got there first).
    pub fn release(&self, subtask: &str, token: &str) -> Result<(), ClaimError> {
        let path = self.path_for(subtask);
        let current = match self.read_lease(&path) {
            Ok(lease) => lease,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(ClaimError::NotClaimed(subtask.to_string()));
            }
            Err(err) => return Err(err.into()),
        };
        if current.token != token {
            return Err(ClaimError::NotHolder {
                subtask: subtask.to_string(),
                token: token.to_string(),
            });
        }
        fs::remove_file(&path)?;
        Ok(())
    }

    /// Reclaim every lease that has expired at the store's time `now_ms`.
    ///
    /// Returns the subtasks whose claims were dropped, so the caller can append a `state:open`
    /// record for each — the sweep decides *which* are dead, the journal records it.
    ///
    /// A claim file that cannot be parsed is **reclaimed**, not kept: it can never be heartbeated
    /// by anyone (no token can match a file that will not read), so leaving it would strand the
    /// subtask for the rest of the session.
    ///
    /// A lease whose **holder is gone** is reclaimed too, without waiting out its expiry (#120).
    /// Expiry alone is a 90 s wait, and the case that matters most is the one where nobody is
    /// heartbeating at all: a session that was killed. On the next start that process is a corpse
    /// and its lease still reads live, so a resume would both report the subtask as in flight and
    /// be refused its row by the CAS for up to a heartbeat-free minute — a stale subtask reported
    /// as live, which is the bug. `pid` is only a hint on a host without `kill` (see
    /// [`pid_is_alive`]), and every doubt resolves to "alive", so the worst case is the old
    /// wait-out-the-lease behaviour rather than a row reclaimed from a live peer.
    ///
    /// # Errors
    ///
    /// [`ClaimError::Io`] when the directory cannot be read or a stale file cannot be removed.
    pub fn sweep(&self, now_ms: u64) -> Result<Vec<String>, ClaimError> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };

        let mut reclaimed = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let subtask = decode_name(&path);
            let dead = match self.read_lease(&path) {
                Ok(lease) => lease.is_expired(now_ms) || !pid_is_alive(lease.pid),
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => true,
            };
            if dead {
                fs::remove_file(&path)?;
                reclaimed.push(subtask);
            }
        }
        reclaimed.sort();
        Ok(reclaimed)
    }

    /// Read and parse one claim file.
    fn read_lease(&self, path: &Path) -> io::Result<Lease> {
        let mut text = String::new();
        fs::File::open(path)?.read_to_string(&mut text)?;
        Lease::from_value(&serde_json::from_str(&text).map_err(io::Error::other)?)
            .map_err(|err| io::Error::other(err.to_string()))
    }

    /// Replace a claim file's contents without ever exposing a half-written one: write a sibling
    /// temp file, sync it, then rename over the target. A reader therefore sees the old lease or
    /// the new one, never a truncated file that would sweep a live subtask.
    fn replace(&self, path: &Path, lease: &Lease) -> Result<(), ClaimError> {
        let tmp = path.with_extension("json.tmp");
        let mut line = serde_json::to_string(&lease.to_value()).map_err(io::Error::other)?;
        line.push('\n');
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)?;
            file.write_all(line.as_bytes())?;
            file.flush()?;
            file.sync_data()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Which state a failed claim ends in — §5's two retry classes.
///
/// A **transient** failure (the provider or model failed; the same work may well succeed on a
/// retry) returns the subtask to `Open` so the planner can hand it out again. A **hard** tool
/// failure (the command itself is wrong) is `Exhausted`, because retrying it unchanged would burn
/// rounds to reach the same error.
///
/// A **parked** row (#973) is not a failure at all: the work is still going somewhere the pool
/// cannot see — a subtask that moved to the background — so the row is `Paused`. That is the state
/// #246 built for exactly this shape: unfinished, out of the pool so it is not handed out beside
/// anything, still visible and still the plan's next step.
///
/// `Running` would look closer, but the claim is released when the round ends, so a `Running` row
/// with no claim file is re-offered to the next round's CAS and re-dispatched — the very double
/// start #973 is about. `Paused` is already excluded from the frontier, and it is the state the
/// restart path produces for a dead holder anyway, so a parked row that loses its process is freed
/// by the mechanism that already exists: the resume sweep pauses it (it already is), and the
/// operator or the lead resumes it.
#[must_use]
pub fn retry_state_for(failure: &Failure) -> NodeState {
    match failure {
        Failure::Transient => NodeState::Open,
        Failure::Hard => NodeState::Exhausted,
        Failure::Parked => NodeState::Paused,
    }
}

/// The failure classes a claim can end in (§5), plus the not-a-failure park (#973).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Provider or model error — retryable.
    Transient,
    /// The tool itself failed (bad command, missing file) — not retried unchanged.
    Hard,
    /// Still running out of sight (#973): not a failure, and not done. Parks the row.
    Parked,
}

/// A unique token for one claim.
///
/// Uniqueness is all that is required (it is compared, never guessed), so the process id plus a
/// per-process counter plus the store's millisecond is enough; nothing here needs entropy.
fn new_token(now_ms: u64) -> String {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{now_ms}-{seq}", std::process::id())
}

/// Whether `pid` still exists, so a lease held by a killed process can be reclaimed at once (#120).
///
/// **The probe is deliberately allowed to be wrong in one direction:** every failure mode other
/// than a positive "gone" answers `true`. A false `true` costs only the wait-out-the-lease it
/// replaced; a false `false` would reclaim a row from a live peer and let two workers execute it.
///
/// Two limits are worth naming. `EPERM` from `kill` means the pid exists under another uid, which
/// is a live holder. And a **recycled** pid reads alive — matching process identity rather than
/// mere existence would need the start time, which the lease does not carry; on a recycled pid the
/// expiry is then what reclaims it, as before.
///
/// A **zombie** is the third, and the one that used to be wrong: `kill(pid, 0)` answers success for
/// a process that has exited but has not been reaped yet, so the lease read as held by a live
/// worker. Nothing will ever do that work again — the zombie has no code to run — so it is gone for
/// our purposes. The case is ordinary, not exotic: a SIGKILLed parent that its own parent never
/// `wait()`s (a pty harness, a supervisor that crashed) leaves exactly this, and the row would then
/// stay `running` and CAS-refused until its lease expired instead of being reclaimed.
#[cfg(target_os = "linux")]
fn pid_is_alive(pid: u32) -> bool {
    // `pid_t` is signed: anything above `i32::MAX` would be a NEGATIVE argument, and `kill` reads a
    // negative pid as a process GROUP (-1 = every process) — so refuse rather than ask about one.
    if pid > i32::MAX as u32 {
        return true;
    }
    // SAFETY: signal 0 only performs the existence/permission check; nothing is delivered.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc != 0 {
        return io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    }
    // Exists. Only a demonstrable zombie flips the answer: an unreadable `/proc` (not mounted, or a
    // race with the reaper) keeps the old "alive" answer, which is the safe direction.
    !is_zombie(pid)
}

/// Whether `pid` is a reaped-pending zombie, from the `state` field of `/proc/<pid>/stat`.
///
/// `comm` is parenthesised and may itself contain spaces and parens (a process named "foo) bar"),
/// so the split is on the LAST `)`; splitting the whole line on whitespace mis-parses those.
#[cfg(target_os = "linux")]
fn is_zombie(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    stat[close + 1..].split_whitespace().next() == Some("Z")
}

/// Other unices get the `kill` probe alone — `/proc` is a Linux interface, and every failure mode
/// must keep reading "alive".
#[cfg(all(unix, not(target_os = "linux")))]
fn pid_is_alive(pid: u32) -> bool {
    // `pid_t` is signed: anything above `i32::MAX` would be a NEGATIVE argument, and `kill` reads a
    // negative pid as a process GROUP (-1 = every process) — so refuse rather than ask about one.
    if pid > i32::MAX as u32 {
        return true;
    }
    // SAFETY: signal 0 only performs the existence/permission check; nothing is delivered.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Without `kill` (Windows) there is no cheap probe, so every lease is taken at its word and the
/// expiry alone reclaims — exactly the behaviour before #120.
#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    true
}

/// Recover the subtask id from a claim filename, undoing [`Claims::path_for`]'s encoding.
fn decode_name(path: &Path) -> String {
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .trim_end_matches(".json");
    let bytes = stem.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&stem[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_claims(tag: &str) -> Claims {
        let dir = std::env::temp_dir().join(format!(
            "jack-claims-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        Claims::new(dir)
    }

    #[test]
    fn the_cas_lets_exactly_one_of_many_threads_win() {
        let claims = temp_claims("race");
        let mut handles = Vec::new();
        for _ in 0..8 {
            let claims = claims.clone();
            handles.push(std::thread::spawn(move || {
                claims.claim("s1", 1_000, DEFAULT_LEASE_MS).is_ok()
            }));
        }
        let wins = handles
            .into_iter()
            .map(|h| h.join().expect("thread"))
            .filter(|won| *won)
            .count();
        assert_eq!(wins, 1, "exactly one caller may take an open subtask");
        assert!(claims.holder("s1").expect("read").is_some());
    }

    #[test]
    fn a_second_claim_is_refused_and_names_the_holder() {
        let claims = temp_claims("refuse");
        let first = claims.claim("s1", 1_000, DEFAULT_LEASE_MS).expect("first");
        let err = claims
            .claim("s1", 1_100, DEFAULT_LEASE_MS)
            .expect_err("second must lose");
        match err {
            ClaimError::AlreadyClaimed { subtask, holder } => {
                assert_eq!(subtask, "s1");
                assert_eq!(holder.expect("holder is readable").token, first.token);
            }
            other => panic!("wrong error: {other}"),
        }
    }

    #[test]
    fn the_sweep_reclaims_on_the_store_clock_whatever_the_worker_believes() {
        let claims = temp_claims("skew");
        // Taken at store time 1_000 with a 90 s lease, so it dies at 91_000 on the STORE's clock.
        claims.claim("s1", 1_000, DEFAULT_LEASE_MS).expect("claim");

        // A worker whose clock runs hours fast still cannot expire a live peer, because it never
        // supplies the time that decides: only the store's now_ms is passed in.
        assert!(
            claims
                .sweep(1_000 + DEFAULT_LEASE_MS - 1)
                .expect("sweep")
                .is_empty(),
            "a live lease must survive a sweep before its expiry"
        );
        assert!(claims.holder("s1").expect("read").is_some());

        // At the store's expiry instant it is reclaimed — and the sweep names it so the caller can
        // append the `open` record.
        assert_eq!(
            claims.sweep(1_000 + DEFAULT_LEASE_MS).expect("sweep"),
            vec!["s1".to_string()]
        );
        assert!(claims.holder("s1").expect("read").is_none());
        // And the subtask is claimable again afterwards.
        claims
            .claim("s1", 91_000, DEFAULT_LEASE_MS)
            .expect("reclaim");
    }

    /// **#120's load-bearing test.** A lease whose holder is dead is reclaimed at once, without
    /// waiting out its expiry — the resume case, where nobody is left to heartbeat.
    #[test]
    fn the_sweep_reclaims_a_lease_whose_holder_is_gone() {
        let claims = temp_claims("dead-holder");
        let lease = claims.claim("s1", 1_000, DEFAULT_LEASE_MS).expect("claim");
        // Rewrite the lease with a pid that cannot exist, leaving the expiry far in the future.
        // Not 0: `kill(0, …)` names the caller's process GROUP, so pid 0 reads alive.
        let dead = Lease {
            pid: i32::MAX as u32,
            ..lease.clone()
        };
        claims
            .replace(&claims.path_for("s1"), &dead)
            .expect("rewrite");
        assert!(
            !dead.is_expired(1_000),
            "the lease must still be live on the clock, or expiry would explain the sweep"
        );
        // At a time the lease is still valid, only the pid can make it dead.
        assert_eq!(claims.sweep(1_000).expect("sweep"), vec!["s1".to_string()]);
        assert!(claims.holder("s1").expect("read").is_none());
    }

    /// The counterpart: a lease held by a **live** process survives, even at a time well inside its
    /// expiry. `std::process::id()` is the one pid guaranteed to exist while the test runs.
    #[test]
    fn the_sweep_keeps_a_lease_held_by_a_live_process() {
        let claims = temp_claims("live-holder");
        let lease = claims.claim("s1", 1_000, DEFAULT_LEASE_MS).expect("claim");
        assert_eq!(
            lease.pid,
            std::process::id(),
            "the claim records its holder"
        );
        assert!(claims.sweep(1_000).expect("sweep").is_empty());
        assert!(claims.holder("s1").expect("read").is_some());
    }

    #[test]
    fn a_heartbeat_extends_the_lease_and_a_stale_token_cannot() {
        let claims = temp_claims("heartbeat");
        let lease = claims.claim("s1", 1_000, 90_000).expect("claim");
        let renewed = claims
            .heartbeat("s1", &lease.token, 80_000, 90_000)
            .expect("heartbeat");
        assert_eq!(renewed.expires_at_ms, 170_000);
        // The sweep at the OLD expiry no longer reclaims it.
        assert!(claims.sweep(91_000).expect("sweep").is_empty());

        assert!(matches!(
            claims.heartbeat("s1", "someone-else", 100_000, 90_000),
            Err(ClaimError::NotHolder { .. })
        ));
        assert!(matches!(
            claims.release("s1", "someone-else"),
            Err(ClaimError::NotHolder { .. })
        ));
        assert_eq!(claims.holder("s1").expect("read"), Some(renewed));
    }

    #[test]
    fn a_worker_that_lost_its_lease_cannot_still_write() {
        let claims = temp_claims("lost");
        let lease = claims.claim("s1", 1_000, 90_000).expect("claim");
        // The sweep reclaims it, then a peer takes it.
        assert_eq!(
            claims.sweep(200_000).expect("sweep"),
            vec!["s1".to_string()]
        );
        let peer = claims.claim("s1", 200_000, 90_000).expect("peer takes it");

        assert!(!claims.holds("s1", &lease.token).expect("holds"));
        assert!(claims.holds("s1", &peer.token).expect("holds"));
        // The resurrected worker's heartbeat and release are both refused.
        assert!(claims
            .heartbeat("s1", &lease.token, 200_000, 90_000)
            .is_err());
        assert!(claims.release("s1", &lease.token).is_err());
        assert_eq!(claims.holder("s1").expect("read"), Some(peer));
    }

    #[test]
    fn a_subtask_id_can_never_choose_a_path_outside_the_directory() {
        let claims = temp_claims("escape");
        let path = claims.path_for("../../etc/passwd");
        assert!(
            path.starts_with(claims.dir()),
            "encoded path {path:?} must stay under {:?}",
            claims.dir()
        );
        assert!(
            !path.to_string_lossy().contains(".."),
            "no traversal segment may survive: {path:?}"
        );
        // And the encoding round-trips, so the sweep reports the id the caller knows.
        assert_eq!(decode_name(&path), "../../etc/passwd");
        // Every shape a `..` could hide in is escaped, not just the leading one: a run of dots at
        // either end, and a dot that only pairs because the name ends next to the `.json` suffix.
        for hostile in ["..", "../x", "a..b", ".", "x.", "...", ".hidden"] {
            let encoded = claims.path_for(hostile);
            let name = encoded
                .file_name()
                .and_then(|n| n.to_str())
                .expect("a name");
            assert!(
                !name.trim_end_matches(".json").contains("..") && !name.contains("/"),
                "{hostile:?} encoded to a traversal-capable name {name:?}"
            );
            assert_eq!(decode_name(&encoded), hostile, "round-trip for {hostile:?}");
        }
        // A subtask named like an ordinary TODO still maps to a readable name.
        assert_eq!(
            claims.path_for("s1").file_name().and_then(|n| n.to_str()),
            Some("s1.json")
        );
        // An interior dot that cannot pair stays readable, so ordinary ids are not mangled.
        assert_eq!(
            claims.path_for("a.b").file_name().and_then(|n| n.to_str()),
            Some("a.b.json")
        );
    }

    #[test]
    fn an_unreadable_claim_file_is_reclaimed_rather_than_stranding_the_subtask() {
        let claims = temp_claims("corrupt");
        let path = claims.path_for("s1");
        fs::create_dir_all(claims.dir()).expect("dir");
        fs::write(&path, b"{not json").expect("write");

        assert_eq!(claims.sweep(1_000).expect("sweep"), vec!["s1".to_string()]);
        assert!(
            !path.exists(),
            "a file nobody can heartbeat must not survive"
        );
        claims.claim("s1", 1_000, 90_000).expect("claimable again");
    }

    #[test]
    fn the_two_retry_classes_are_not_interchangeable() {
        assert_eq!(retry_state_for(&Failure::Transient), NodeState::Open);
        assert_eq!(retry_state_for(&Failure::Hard), NodeState::Exhausted);
        // A transient failure is retried; a hard one is not. Keeping them distinct is the point.
        assert_ne!(
            retry_state_for(&Failure::Transient),
            retry_state_for(&Failure::Hard)
        );
    }

    #[test]
    fn a_lease_round_trips_through_its_wire_form() {
        let lease = Lease {
            token: "t".to_string(),
            pid: 42,
            expires_at_ms: 9_000,
        };
        assert_eq!(Lease::from_value(&lease.to_value()).expect("parse"), lease);
        assert!(Lease::from_value(&json!({"token": "t"})).is_err());
        assert!(lease.is_expired(9_000));
        assert!(!lease.is_expired(8_999));
    }

    /// A **zombie** holder is gone: `kill(pid, 0)` still answers for it, so without the `/proc`
    /// check the lease read as held by a live worker that could never run again, and the row stayed
    /// `running` and CAS-refused until the lease expired.
    ///
    /// The child is deliberately never `wait()`ed — that is exactly what leaves it `<defunct>`. The
    /// loop waits for the state to actually BE `Z`: exiting and the transition are not one step, and
    /// a probe taken in between correctly reads the still-live process.
    ///
    /// The child **blocks** rather than `exit 0`s immediately, because a one-shot exit races the
    /// first assertion: the shell can be gone before the probe runs, so "it is alive now" would be
    /// intermittent for a reason unrelated to the fix. Reading stdin gives it something to wait on.
    /// `child.kill()` then ends it without reaping, which is the zombie we want.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_zombie_holder_is_not_alive() {
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("read _ || true")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("spawn a child to abandon");
        let pid = child.id();
        assert!(
            pid_is_alive(pid),
            "the child should be alive while it waits"
        );
        child.kill().expect("kill the child to make it a zombie");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !is_zombie(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "the child never became a zombie, so the probe was never exercised"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !pid_is_alive(pid),
            "a zombie holds no work; it must read as gone"
        );
        let _ = child.wait();
        assert!(!pid_is_alive(pid), "a reaped pid must read as gone");
    }
}
