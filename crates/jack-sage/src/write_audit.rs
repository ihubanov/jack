//! Debug-only **write audit** for the REPLACES supersession arm (#456).
//!
//! The REPLACES A/B needs evidence that a replacement was actually carried on the wire and that
//! the node applied it. A 2xx only proves the write was **accepted**; it says nothing about the
//! old record becoming `deprecated`. This module emits the data the scoring harness consumes —
//! never a verdict, a threshold, or a pass/fail bound.
//!
//! # What is recorded
//!
//! One JSONL line per event:
//!
//! ```json
//! {"event":"arm","replaces_arm":"on"}
//! {"event":"write","accepted_write_id":"m1","replacement_forwarded":true,
//!  "replaces_old_id":"m0","new_id":"m1",
//!  "readback":{"ran":true,"old_deprecated":true,"new_present":true},"applied":true}
//! ```
//!
//! * `accepted_write_id` — the `memory_id` the node returned on submit, when it returned one.
//! * `replacement_forwarded` — whether the submit body carried `replaces_memory_id` at all.
//! * `replaces_old_id` / `new_id` — the replacement pair as sent/returned.
//! * `readback` — the result of the post-write read-back. `null` fields mean **not measured**
//!   (the query did not run or failed), never `false`. Since #487 the read-back runs for **every**
//!   write, not only a replacement: `new_present` says whether the accepted record came back
//!   `committed`, `new_held` says whether it came back accepted-but-`proposed` (held by the memory
//!   gate), and `ran` says whether the queries completed at all.
//! * `applied` — **derived only from `readback`**: `true` iff the old id was observed
//!   `deprecated` AND the new content/id was observed present. `null` when no replacement was
//!   forwarded. A 2xx submit can never set this true.
//!
//! # Activation (default OFF)
//!
//! A file is written **iff** one of these resolves a path, in this order:
//!
//! 1. `JACK_SAGE_WRITE_AUDIT` set to a non-empty path — that exact path wins, debug or not.
//! 2. `--debug` on and no env path — `<config-home>/debug/sage-write-audit.jsonl` (honouring
//!    `JACK_CONFIG_DIR`, so a scratch home keeps the audit beside its own debug log).
//! 3. Otherwise — no path, no file, no I/O.
//!
//! # The size cap (never unbounded)
//!
//! Every append is refused once [`MAX_AUDIT_BYTES`] (5 MiB) would be exceeded: the file is a
//! **fixed prefix** of the session's events and is never truncated or rotated. A single line
//! larger than the whole cap is likewise dropped, so the bound is a hard ceiling on the file.
//!
//! # Local only
//!
//! The file holds memory ids and audit notes. It is a **debug artifact**: never shipped in an
//! installed bundle, never committed, and never uploaded. Every I/O error is swallowed
//! (fail-open), because an audit must never affect a turn.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

/// The env path for the write-audit JSONL (`JACK_SAGE_WRITE_AUDIT`).
pub const WRITE_AUDIT_ENV: &str = "JACK_SAGE_WRITE_AUDIT";

/// The audit file written when `--debug` is on and [`WRITE_AUDIT_ENV`] names no path.
pub const AUDIT_FILE_NAME: &str = "sage-write-audit.jsonl";

/// The hard size ceiling for one audit file: 5 MiB.
pub const MAX_AUDIT_BYTES: u64 = 5 * 1024 * 1024;

/// Serialises the size check and the append so two write sites cannot race past the cap or
/// interleave a line.
static APPEND_LOCK: Mutex<()> = Mutex::new(());

/// The post-write read-back observation.
///
/// Every field is deliberately `Option`-bearing: `ran=false` and `None` mean **not measured**,
/// which is distinct from a measured `false`.
///
/// #487: the read-back is **not** replacement-only. Every write is read back, so `new_present`
/// (and `new_held`) describe a plain write just as much as a replacement's new half.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Readback {
    /// Whether the read-back queries completed at all.
    pub ran: bool,
    /// Whether the old id was observed with status `deprecated`.
    pub old_deprecated: Option<bool>,
    /// Whether the new content (or its id) was observed committed.
    pub new_present: Option<bool>,
    /// Whether the new content (or its id) was observed **held for review** (`proposed`): the
    /// node accepted the write but the memory gate has not committed it to durable knowledge.
    pub new_held: Option<bool>,
    /// #485: whether the **id lookup** — `GET /v1/memory/{id}`, which needs no embedding —
    /// observed the accepted record with status `deprecated`.
    ///
    /// A `deprecated` record landed and was later superseded: the write is **confirmed**, not
    /// missing, and must never be reported as "not stored". Only the embed-failure fallback in
    /// [`crate::wire`] sets this field.
    pub new_superseded: Option<bool>,
    /// #485: the node **accepted** the submit, but the write could not be verified by any route —
    /// the embedding service failed and there was no accepted id to look up, that lookup itself
    /// could not answer, **or** the submit was `Indeterminate` (HTTP 202 / `status:"indeterminate"`,
    /// whose tx the node's signer fence is still holding and reconciles by `tx_hash`) and the
    /// read-back ran before the tx landed.
    ///
    /// This is NOT a missing record: the node took the write. The model must be told "accepted by
    /// the node, not verified" — never "not stored" and never to re-send it. (In
    /// `~/.jack/debug/sage-write-audit.jsonl`, 87 of the 87 accepted ids behind
    /// `readback.ran == false` were in the live store; all of them had been told to re-send.)
    ///
    /// It outranks a measured `Missing` ([`Self::confirmation`]): a read-back that ran and saw
    /// nothing does **not** prove the record is absent when the node answered `Indeterminate`.
    pub accepted_unverified: bool,
}

/// What the read-back says about the write itself (#487), independent of any replacement arm.
///
/// This is the value the model-visible verdict is derived from: a submit's 2xx is never an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmation {
    /// The record came back from the read-back with status `committed`.
    Committed,
    /// The record came back, but the memory gate is holding it `proposed`. It is in the store
    /// (recallable) yet not durable knowledge — confirmed, not settled.
    Held,
    /// #485: the accepted id was looked up without an embedding and observed `deprecated`. The
    /// record landed and was later superseded, so the write is **confirmed** — a `deprecated`
    /// record is not a missing one.
    Superseded,
    /// The read-back ran and found the write nowhere: the write is **NOT** confirmed.
    Missing,
    /// The read-back could not run, and no accepted id existed to look up either — the write is
    /// **NOT verified** (but the node did accept it).
    Unconfirmed,
    /// #485: the node accepted the submit, but verification was impossible (embedding failed and
    /// no id — the id lookup failed too — or the submit was `Indeterminate` and the tx had not
    /// landed at read-back). The write is **accepted by the node, not verified**: it must NOT be
    /// reported as failed or "not stored", and the model must not re-send it.
    AcceptedUnverified,
}

impl Readback {
    /// Whether the read-back **proves** the replacement applied: it ran and observed both the old
    /// id deprecated and the new record present. A submit's 2xx is never part of this judgement.
    #[must_use]
    pub fn is_applied(&self) -> bool {
        self.ran && self.old_deprecated == Some(true) && self.new_present == Some(true)
    }

    /// What this read-back says about the write, as a [`Confirmation`].
    #[must_use]
    pub fn confirmation(&self) -> Confirmation {
        if self.new_present == Some(true) {
            return Confirmation::Committed;
        }
        // #485: a `deprecated` record is one that landed and was later superseded, so the write
        // is confirmed — only the embedding-free id lookup can produce this arm.
        if self.new_superseded == Some(true) {
            return Confirmation::Superseded;
        }
        if self.new_held == Some(true) {
            return Confirmation::Held;
        }
        // #485: the submit was `Indeterminate` (the node's signer fence still holds the tx, or a
        // 202/`status:"indeterminate"` body) and the read-back found nothing yet. A read-back that
        // ran before the tx landed is NOT proof the record is absent, so this outranks `Missing`:
        // the write is "accepted by the node, not verified", never "not stored … re-send it".
        if self.accepted_unverified {
            return Confirmation::AcceptedUnverified;
        }
        if self.ran {
            return Confirmation::Missing;
        }
        Confirmation::Unconfirmed
    }

    /// The model-facing reason this write is **not confirmed**, or `None` when it is (#487).
    ///
    /// The audit JSONL is debug-only and off by default, so this string is the signal the model
    /// actually sees: an unconfirmed write is a failed write (#185), never a success-shaped
    /// result with a quiet note.
    #[must_use]
    pub fn unconfirmed_reason(&self) -> Option<String> {
        match self.confirmation() {
            Confirmation::Committed | Confirmation::Held | Confirmation::Superseded => None,
            Confirmation::Missing => Some(
                "the write was NOT confirmed: the node accepted the submit, but the read-back \
                 queried the store and did not find the record (neither `committed` nor held \
                 `proposed`). Treat it as not stored and re-send it if it matters."
                    .into(),
            ),
            Confirmation::Unconfirmed => Some(
                "the write was NOT confirmed: the node accepted the submit, but the read-back \
                 query could not run, so nothing proves the record landed. Treat it as not stored \
                 and re-send it if it matters."
                    .into(),
            ),
            // #485: the node accepted the write; only the proof is missing. This is NOT a failed
            // write — `None` so the submit returns Ok, and the wording the model sees comes from
            // the turn receipt, never from the "not stored" string.
            Confirmation::AcceptedUnverified => None,
        }
    }
}

/// Resolve the audit path **purely** — the testable core of [`audit_path`].
///
/// `debug` says whether the session's `--debug` sink exists; `get` is an env getter shaped like
/// [`jack_config::env_first_set`] (first non-empty key wins); `home` is the user's home directory.
/// A non-empty [`WRITE_AUDIT_ENV`] always wins; the debug default needs a home and a debug session.
#[must_use]
pub fn audit_path_from(
    debug: bool,
    get: impl Fn(&[&str]) -> Option<String>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = get(&[WRITE_AUDIT_ENV])
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(path));
    }
    if !debug {
        return None;
    }
    let home = home?;
    let config_home =
        jack_config::resolve_config_home(get(jack_config::CONFIG_DIR_KEYS).as_deref(), home);
    Some(config_home.join("debug").join(AUDIT_FILE_NAME))
}

/// Resolve the audit path from the process environment. `debug` is whether the session's debug
/// sink exists (`--debug` / `--debug-file`).
#[must_use]
pub fn audit_path(debug: bool) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    audit_path_from(debug, jack_config::env_first_set, home.as_deref())
}

/// The startup arm assertion: which REPLACES arm this process is running.
#[must_use]
pub fn arm_record(replaces: bool) -> Value {
    json!({
        "event": "arm",
        "replaces_arm": if replaces { "on" } else { "off" },
    })
}

/// Build one replacement-audit record: the outcome of the four-call supersession protocol
/// (`GET` old, submit new, poll new, challenge old) plus the witness read.
///
/// `outcome` is the protocol's own word — `realised` only when the OLD record was observed
/// `deprecated` on the node after the challenge; `challenge_refused` and `not_observed` are
/// explicitly **not** success. `reason` carries the node's refusal or the precondition that
/// stopped the attempt, so a skip is never silent.
#[must_use]
pub fn replacement_record(
    old_id: &str,
    new_id: Option<&str>,
    outcome: &str,
    reason: Option<&str>,
) -> Value {
    json!({
        "event": "replacement",
        "replaces_old_id": old_id,
        "new_id": new_id,
        "outcome": outcome,
        "reason": reason,
    })
}

/// Build one write-audit record.
///
/// `accepted_write_id` is whatever the node returned (`None` when it returned no id).
/// `replaces_old_id` is the old record of a replacement attempt, if any. `applied` is derived
/// from `readback` alone — a successful submit is **not** evidence the replacement took effect.
#[must_use]
pub fn write_record(
    accepted_write_id: Option<&str>,
    replaces_old_id: Option<&str>,
    readback: &Readback,
) -> Value {
    let forwarded = replaces_old_id.is_some();
    json!({
        "event": "write",
        "accepted_write_id": accepted_write_id,
        "replacement_forwarded": forwarded,
        "replaces_old_id": replaces_old_id,
        "new_id": accepted_write_id,
        "readback": {
            "ran": readback.ran,
            "old_deprecated": readback.old_deprecated,
            "new_present": readback.new_present,
            "new_held": readback.new_held,
            "new_superseded": readback.new_superseded,
            "accepted_unverified": readback.accepted_unverified,
            "confirmation": match readback.confirmation() {
                Confirmation::Committed => "committed",
                Confirmation::Held => "held",
                Confirmation::Superseded => "superseded",
                Confirmation::Missing => "missing",
                Confirmation::Unconfirmed => "unconfirmed",
                Confirmation::AcceptedUnverified => "accepted_unverified",
            },
        },
        "applied": if forwarded { Some(readback.is_applied()) } else { None },
    })
}

/// Append one record to `path`, capped at [`MAX_AUDIT_BYTES`], fail-open.
///
/// A `None` path (audit off) does no I/O at all. Parent directories are created for a path that
/// does not exist yet; any failure is ignored, because a diagnostic must never affect a turn.
pub fn append(path: Option<&Path>, record: &Value) {
    let Some(path) = path else {
        return;
    };
    append_capped(path, record, MAX_AUDIT_BYTES);
}

/// [`append`] with an explicit ceiling, so the cap is testable with a handful of bytes. The check
/// and the write run under one process-wide lock: the file is a hard ceiling, not a target.
pub(crate) fn append_capped(path: &Path, record: &Value, cap: u64) {
    let Ok(mut line) = serde_json::to_string(record) else {
        return;
    };
    line.push('\n');
    let _guard = APPEND_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let current = std::fs::metadata(path).map_or(0, |meta| meta.len());
    let next = current.saturating_add(line.len() as u64);
    if current >= cap || next > cap {
        return;
    }
    if let Some(parent) = path.parent() {
        // #578: the audit log is diagnostic but under the config home; born owner-only with its home.
        let _ = jack_config::create_private_dir_all(parent);
    }
    if let Ok(mut file) = jack_config::open_private_append(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "jack-sage-audit-{tag}-{}-{n}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn audit_is_off_by_default() {
        let home = Path::new("/home/u");
        assert_eq!(audit_path_from(false, |_| None, Some(home)), None);
        let blank = |keys: &[&str]| (keys == [WRITE_AUDIT_ENV]).then(String::new);
        assert_eq!(audit_path_from(false, blank, Some(home)), None);
    }

    #[test]
    fn the_env_path_wins_over_the_debug_default() {
        let home = Path::new("/home/u");
        let env = |keys: &[&str]| {
            (keys == [WRITE_AUDIT_ENV]).then(|| "/tmp/sage-audit.jsonl".to_string())
        };
        assert_eq!(
            audit_path_from(true, env, Some(home)),
            Some(PathBuf::from("/tmp/sage-audit.jsonl"))
        );
        assert_eq!(
            audit_path_from(false, env, Some(home)),
            Some(PathBuf::from("/tmp/sage-audit.jsonl"))
        );
    }

    #[test]
    fn debug_defaults_under_the_config_home() {
        let home = Path::new("/home/u");
        assert_eq!(
            audit_path_from(true, |_| None, Some(home)),
            Some(PathBuf::from("/home/u/.jack/debug/sage-write-audit.jsonl"))
        );
        let cfg = |keys: &[&str]| {
            (keys == jack_config::CONFIG_DIR_KEYS).then(|| "/scratch/cfg".to_string())
        };
        assert_eq!(
            audit_path_from(true, cfg, Some(home)),
            Some(PathBuf::from("/scratch/cfg/debug/sage-write-audit.jsonl"))
        );
        assert_eq!(audit_path_from(true, |_| None, None), None);
    }

    #[test]
    fn the_arm_record_names_the_arm() {
        assert_eq!(arm_record(true)["replaces_arm"], "on");
        assert_eq!(arm_record(false)["replaces_arm"], "off");
    }

    /// Guardrail class 3: acceptance is NOT application. An accepted replacement with no
    /// read-back is recorded as `applied=false`, and the id alone never flips it.
    #[test]
    fn an_accepted_replacement_without_readback_is_not_applied() {
        let record = write_record(Some("new-1"), Some("old-1"), &Readback::default());
        assert_eq!(record["replacement_forwarded"], true);
        assert_eq!(record["accepted_write_id"], "new-1");
        assert_eq!(record["readback"]["ran"], false);
        assert_eq!(
            record["applied"], false,
            "a 2xx/submit id is never proof the replacement applied"
        );
    }

    /// Only a read-back that observed BOTH the old id deprecated and the new record present
    /// marks the replacement applied.
    #[test]
    fn only_a_complete_readback_marks_a_replacement_applied() {
        let partial = Readback {
            ran: true,
            old_deprecated: Some(true),
            new_present: None,
            new_held: None,
            ..Readback::default()
        };
        assert_eq!(
            write_record(Some("n"), Some("o"), &partial)["applied"],
            false
        );

        let full = Readback {
            ran: true,
            old_deprecated: Some(true),
            new_present: Some(true),
            new_held: None,
            ..Readback::default()
        };
        assert_eq!(write_record(Some("n"), Some("o"), &full)["applied"], true);
    }

    /// The replacement event names its own outcome and reason; only `realised` is success.
    #[test]
    fn a_replacement_event_names_the_outcome_and_reason() {
        let record = replacement_record(
            "old-1",
            Some("new-1"),
            "challenge_refused",
            Some("challenge HTTP 403: not the domain owner"),
        );
        assert_eq!(record["event"], "replacement");
        assert_eq!(record["replaces_old_id"], "old-1");
        assert_eq!(record["new_id"], "new-1");
        assert_eq!(record["outcome"], "challenge_refused");
        assert!(record["reason"].as_str().unwrap().contains("403"));
    }

    #[test]
    fn no_replacement_records_a_null_applied() {
        let record = write_record(Some("m1"), None, &Readback::default());
        assert_eq!(record["replacement_forwarded"], false);
        assert_eq!(record["applied"], Value::Null);
    }

    #[test]
    fn each_event_is_one_json_line() {
        let dir = scratch("lines");
        let path = dir.join("audit.jsonl");
        append(Some(&path), &arm_record(true));
        append(
            Some(&path),
            &write_record(Some("n"), Some("o"), &Readback::default()),
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "one line per event: {text:?}");
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["event"], "arm");
        let second: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["event"], "write");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_audit_stops_at_the_size_cap() {
        let dir = scratch("cap");
        let path = dir.join("audit.jsonl");
        // The cap is derived from the record, not hardcoded: #487 added the `readback` fields and
        // a record is ~237 bytes, so a fixed 200 refused the FIRST append and left no file to
        // measure. Room for exactly one line pins the mechanism — the first append lands, the
        // second is refused.
        let one = serde_json::to_string(&write_record(Some("m0"), None, &Readback::default()))
            .expect("a write record must serialize");
        let cap = one.len() as u64 * 2 - 1;
        for n in 0..100 {
            let id = format!("m{n}");
            append_capped(
                &path,
                &write_record(Some(&id), None, &Readback::default()),
                cap,
            );
        }
        let first = std::fs::metadata(&path).unwrap().len();
        assert!(
            first <= cap,
            "the file never exceeds the cap: {first} <= {cap}"
        );
        for n in 100..200 {
            let id = format!("m{n}");
            append_capped(
                &path,
                &write_record(Some(&id), None, &Readback::default()),
                cap,
            );
        }
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            first,
            "the cap refuses later appends instead of growing the file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit_off_does_no_io() {
        append(None, &arm_record(true));
    }

    /// #485: a submit the node answered `Indeterminate` (HTTP 202 / `status:"indeterminate"`, its
    /// tx still fenced/in-flight) leaves `accepted_unverified` set. A read-back that RAN before the
    /// tx landed finds nothing — and that must NOT be read as `Missing`: it is "accepted by the
    /// node, not verified", `unconfirmed_reason()` is `None` (never "not stored … re-send it").
    ///
    /// Fails on main, where `if self.ran { Missing }` came first and every 202 submit was reported
    /// as a failed write.
    #[test]
    fn an_indeterminate_accepted_write_is_accepted_unverified_not_missing() {
        let accepted_unverified = Readback {
            ran: true,
            new_present: Some(false),
            new_held: Some(false),
            accepted_unverified: true,
            ..Readback::default()
        };
        assert_eq!(
            accepted_unverified.confirmation(),
            Confirmation::AcceptedUnverified,
            "a 202 submit whose read-back has not seen the tx yet is accepted, not missing"
        );
        assert!(
            accepted_unverified.unconfirmed_reason().is_none(),
            "an accepted-unverified write must never be reported as a failed write: {:?}",
            accepted_unverified.unconfirmed_reason()
        );
    }

    /// The control for the arm above: the same measured absence WITHOUT the `Indeterminate`
    /// signal is still a genuine miss — the node accepted a plain 2xx and the store has no record.
    /// A fix that swallowed this would launder a lost write.
    #[test]
    fn a_measured_miss_without_the_indeterminate_signal_is_still_missing() {
        let missing = Readback {
            ran: true,
            new_present: Some(false),
            new_held: Some(false),
            ..Readback::default()
        };
        assert_eq!(missing.confirmation(), Confirmation::Missing);
        let reason = missing
            .unconfirmed_reason()
            .expect("a genuine miss must still be reported");
        assert!(
            reason.contains("did not find the record"),
            "the miss keeps its wording: {reason}"
        );
    }
}
