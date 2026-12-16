//! #318 (fix E, phase 1): the retrospective evidence behind a reasoning refusal and a swap.
//!
//! A measured design proves a stop rule by **shadow**: on a training job that gave up or ran out
//! of budget, a copy of the job was played on with no budget limit, always taking the best-recorded
//! action. Every situation the copy managed to clear became `fixable +1`; the situation it finally
//! wedged in became `dead +1`. A give-up in a situation the shadows proved fixable was then swapped
//! for the best action, and (training-only) a real action in a situation the shadows proved dead was
//! forced to a stop. On three models that measured as a win (DeepSeek +30, Qwen3.6 +39, gateway
//! Qwen4 +52).
//!
//! Jack has **no live replays** — a deep copy of a repo and a shell is not free, and one noisy
//! replay proves nothing — so this port is **retrospective**: the same counts are accumulated from
//! what already happened in this tree's own runs. A signature later cleared by a step or a job is a
//! fixable proof with the action that did it; a signature a job ended stuck on, never cleared, is a
//! dead proof.
//!
//! ## What is in scope, and what is not
//!
//! Only two decisions are made here, and both leave the run to the model:
//!
//! - **Refuse a give-up on a proven-fixable signature.** The model picked the give-up kind, the
//!   signature has at least [`MIN_FIXABLE_PROOFS`] fixable proofs and no dead proof → the caller is
//!   handed a directive naming the best-proven action instead of ending the run.
//! - **Proven-fix swap.** The model picked a real action it has already tried at least
//!   [`MIN_SWAP_TRIES`] times on this signature without ever clearing it, while another action has
//!   cleared it at least [`MIN_FIXABLE_PROOFS`] times → the caller is steered to the proven one.
//!
//! Anything else — mixed evidence, below either threshold, no evidence at all — is
//! [`StopVerdict::Allow`]:
//! the model's own pick stands. **Mix is the load-bearing case**: the refusal only fires
//! while `dead == 0`, because a signature that has also been a dead end is not proven fixable, and
//! refusing a give-up on it would be exactly the wrong stop the rule exists to prevent.
//!
//! A **forced stop** (#318 item 5, operator-approved) is rule (1): a signature the evidence proves
//! dead — at least [`MIN_DEAD_PROOFS`] dead proofs and NOT ONE fixable proof — ends the job when
//! the model picks a real action on it. It is gated on its own switch
//! ([`ENV_REASONING_STOPS_FORCE`], default OFF) at the caller, which is where the job can actually
//! be ended; [`decide`] only returns [`StopVerdict::ForceStop`]. Mixed evidence — any fixable proof
//! at all — never forces: a signature that has ever been cleared is not proven dead.
//!
//! ## Exploration is the caller's filter
//!
//! The measurement applied both rules to the model's **own** picks, never to an exploration pick, so a
//! deliberate experiment is not immediately overruled. [`decide`] cannot see that distinction —
//! the caller filters exploration picks and simply does not call it for one. [`StopEvidence`]
//! additionally refuses to *nominate* a barely-proven action: [`best_action`] skips any action
//! with fewer than [`MIN_FIXABLE_PROOFS`] clears, so a single lucky try cannot become the target.
//!
//! ## The key
//!
//! [`situation_signature`] reduces a stuck point to the error class plus the failing
//! tool/command/test with paths, numbers and hashes stripped ([`EVIDENCE_KEYS`] keys are kept, LRU).
//! Two runs of the same failure must produce the same key or the counts never add up; a different
//! failure must produce a different one or the counts are attributed to the wrong fault.
//!
//! ## Storage
//!
//! Evidence persists as newline-delimited JSON beside the reasoning agent's lesson store, replayed
//! into the LRU on open. Every read tolerates a short tail, on the same discipline as
//! [`crate::reasoning::LessonFileStore`]: a crash truncates bytes, so the final line may be a
//! fragment and is dropped; a bad line anywhere earlier is corruption and is skipped as well,
//! because the store is a cache of counts and losing one is cheaper than refusing to open.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// The main switch (#318). Off by default; piece B reads it with the sibling flags' parser.
pub const ENV_REASONING_STOPS: &str = "JACK_REASONING_STOPS";

/// The sub-flag for the **swap** arm (item 4), which the peer's Qwen4 arm-F result is still
/// pending on. Separate so the refusal half can ship alone.
pub const ENV_REASONING_STOPS_SWAP: &str = "JACK_REASONING_STOPS_SWAP";

/// The sub-flag for the **forced stop** arm (item 5, operator-approved): when a signature is
/// proven dead and the model picks a real action on it, the run ends (a give-up). Default OFF,
/// separate so the refusal half keeps shipping alone.
pub const ENV_REASONING_STOPS_FORCE: &str = "JACK_REASONING_STOPS_FORCE";

/// Dead proofs a signature needs before a real action on it is forced to a stop, when it has no
/// fixable proof at all. One dead proof is one ended run; two are a pattern.
pub const MIN_DEAD_PROOFS: u32 = 2;

/// Independent fixable proofs a signature needs before a give-up on it is refused, and clears an
/// action needs before it is nominated as the target. The issue's "at least 2 independent fixable
/// proofs": one proof is one run, and one run is what the count is there to outvote.
pub const MIN_FIXABLE_PROOFS: u32 = 2;

/// Tries a picked action needs, with no clear at all, before it is challenged. The issue's "at
/// least 3 tries and 0 clears": two is an unlucky pair, three is a pattern.
pub const MIN_SWAP_TRIES: u32 = 3;

/// How many signatures are kept. Beyond this the least recently touched is dropped, so one very
/// busy project cannot crowd the store with signatures this work never returns to.
pub const EVIDENCE_KEYS: usize = 512;

/// The longest a signature's failure text is kept, in bytes. The normalised failure is the tail of
/// the key and its head is the error class, so a truncation drops the least discriminating end.
/// Bounded so one failing tool that echoes a file cannot put a kilobyte into every key.
const SIGNATURE_TEXT_MAX: usize = 160;

/// The separator between the tool and the failure inside a signature. Chosen because it survives
/// normalisation (no separator character is ever produced by it).
const SIGNATURE_SEP: &str = " :: ";

// ---------------------------------------------------------------------------------------------
// The signature.
// ---------------------------------------------------------------------------------------------

/// A stable key for one stuck point: the tool/command/test plus the failure, both reduced.
///
/// The reduction runs in the issue's stated order and each step exists for a reason:
///
/// 1. **Hashes** — hex runs of 7+ *holding at least one digit* are stripped. A commit sha, a short
///    object id or a checksum changes on every run and carries no class; the digit requirement keeps
///    an all-letter word like `address` from being eaten.
/// 2. **Paths** — a path token keeps only its basename, so `/work/a/src/x.rs` and `/work/b/src/x.rs`
///    are the same failure while `x.rs` and `y.rs` stay different. A trailing `:line:col` is dropped
///    with it by step 3.
/// 3. **Numbers** — trailing `:line:col` groups, then every remaining digit run, are replaced by one
///    `#`. Timestamps, durations, byte counts and line numbers all move between runs; the `#` keeps
///    them visible as "a number was here" so `exit #` does not become `exit`.
/// 4. **Whitespace and case** — runs of whitespace collapse to one space and the text lowercases,
///    so indentation, wrapping and capitalisation cannot fork a signature.
///
/// The tool goes through the same reduction (a command carries paths of its own), and the two
/// halves are joined by [`SIGNATURE_SEP`].
///
/// The result is bounded by [`SIGNATURE_TEXT_MAX`] bytes, cut on a character boundary. The cut is
/// at the end, which is the failure's tail and therefore the least discriminating part: the tool
/// and the error class — the two things that tell two stuck points apart — are at the front.
#[must_use]
pub fn situation_signature(tool: &str, failure: &str) -> String {
    let mut key = reduce(tool);
    key.push_str(SIGNATURE_SEP);
    key.push_str(&reduce(failure));
    if key.len() > SIGNATURE_TEXT_MAX {
        let boundary = key
            .char_indices()
            .map(|(at, _)| at)
            .filter(|at| *at <= SIGNATURE_TEXT_MAX)
            .max()
            .unwrap_or(0);
        key.truncate(boundary);
        // Do not leave a half word: the cut word is dropped rather than kept as a fragment that
        // another run's longer text would not reproduce.
        if let Some(space) = key.rfind(' ') {
            key.truncate(space);
        }
    }
    key
}

/// One half of [`situation_signature`]: the reduction, without the truncation.
fn reduce(text: &str) -> String {
    let mut words: Vec<String> = text
        .split_whitespace()
        .map(|word| {
            // STEP 1 (hash) is per word so a hex run cannot span two words.
            let word = strip_hashes(word);
            // STEP 2 (path) keeps the basename; the last `/` is the only one that matters.
            let word = word.rsplit('/').next().unwrap_or(&word).to_string();
            // STEP 3 (numbers): the trailing `:line:col` group first, so the basename stays whole,
            // then any digit run still left.
            let mut word = strip_trailing_locations(&word);
            if word.contains(|c: char| c.is_ascii_digit()) {
                word = strip_digits(&word);
            }
            word
        })
        // A word can reduce to nothing (it was a bare hash or number set); dropping it keeps the
        // spacing stable instead of leaving a double gap.
        .filter(|word| !word.is_empty())
        .collect();
    words.shrink_to_fit();
    // STEP 4 (whitespace, case). `to_lowercase` rather than `to_ascii_lowercase` so a non-ASCII
    // failure text — an accented path, a localised tool message — folds the same way every run.
    words.join(" ").to_lowercase()
}

/// Whether `ch` may sit inside a hash run.
fn is_hash_char(ch: char) -> bool {
    ch.is_ascii_hexdigit()
}

/// Whether `ch` could still be part of an identifier, which is what disqualifies an inner run.
fn is_identifier_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
}

/// Replace every standalone hex run of 7+ carrying at least one digit with nothing.
///
/// Char-wise rather than byte-wise so a non-ASCII neighbourhood survives intact.
fn strip_hashes(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if !is_hash_char(ch) {
            out.push(ch);
            continue;
        }
        let mut end = start + ch.len_utf8();
        let mut has_digit = ch.is_ascii_digit();
        while let Some(&(at, next)) = chars.peek() {
            if !is_hash_char(next) {
                break;
            }
            has_digit |= next.is_ascii_digit();
            end = at + next.len_utf8();
            chars.next();
        }
        let run = &word[start..end];
        // A run inside a longer word (an identifier) is not a hash: a hash is a whole token, so
        // something that cannot be hex must border it on both sides.
        let before = word[..start]
            .chars()
            .next_back()
            .is_some_and(is_identifier_char);
        let after = word[end..].chars().next().is_some_and(is_identifier_char);
        if run.len() >= 7 && has_digit && !before && !after {
            continue;
        }
        out.push_str(run);
    }
    out
}

/// Drop trailing `:N` groups — a compiler's `file.rs:12:3`, a log's `at 12:3`.
///
/// Peels from the right until the segment after the last `:` is not a number, so a `:line:col`
/// pair goes entirely and an interior `:3` in `12:3:4` does too. A trailing `:` with nothing after
/// it is left for [`strip_digits`], which cannot confuse it for a location.
fn strip_trailing_locations(word: &str) -> String {
    let mut word = word;
    while let Some((head, tail)) = word.rsplit_once(':') {
        if tail.is_empty() || !tail.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        word = head;
    }
    word.to_string()
}

/// Replace each digit run with one `#`.
fn strip_digits(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut in_run = false;
    for ch in word.chars() {
        if ch.is_ascii_digit() {
            if !in_run {
                out.push('#');
                in_run = true;
            }
        } else {
            out.push(ch);
            in_run = false;
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The evidence.
// ---------------------------------------------------------------------------------------------

/// What one action has done in one signature.
#[derive(Debug, Default, Clone, Copy)]
struct ActionCounts {
    /// How many times it was taken.
    tries: u32,
    /// How many of those cleared the signature.
    clears: u32,
}

/// Everything known about one signature. The counters saturate rather than wrap: a signature that
/// has been cleared four billion times is still "proven", and wrapping to zero would unprove it.
#[derive(Debug, Default, Clone)]
struct Entry {
    /// Independent proofs that this signature is fixable at all.
    fixable: u32,
    /// Proofs that this signature is a dead end.
    dead: u32,
    /// The per-action record. `BTreeMap` because [`StopEvidence::best_action`] must break a
    /// posterior tie the same way on every run, and sorted-key iteration gives that for free.
    actions: BTreeMap<String, ActionCounts>,
}

/// The retrospective evidence store: counts per signature, capped in an LRU, persisted.
///
/// The store is a **cache of counts**, not a ledger: an evicted or corrupt entry costs a re-learning
/// of that signature and nothing else, which is why every write here is fail-soft and no caller has
/// to handle an error.
#[derive(Debug)]
pub struct StopEvidence {
    /// Where the store replays from and appends to. Opening never fails; a path that cannot be
    /// written simply leaves the store in-memory to that point.
    path: PathBuf,
    /// The evidence by signature.
    entries: HashMap<String, Entry>,
    /// Recency order, least recently touched first. A `Vec` because the cap is [`EVIDENCE_KEYS`]
    /// and only the front is ever removed.
    order: Vec<String>,
}

impl StopEvidence {
    /// Open the store at `path`, replaying whatever whole records it already holds.
    ///
    /// The caller passes `<config_home>/lessons/stop-evidence.jsonl`, so the evidence sits beside
    /// the lesson store it is derived from.
    #[must_use]
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut store = Self {
            path,
            entries: HashMap::new(),
            order: Vec::new(),
        };
        store.replay();
        store
    }

    /// This store's file. Exposed so a caller (a `vitals` line, a test) can name where the counts
    /// live without re-deriving the path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Record that `action` cleared `signature`: one fixable proof, and one try and one clear for
    /// the action.
    pub fn record_fixable(&mut self, signature: &str, action: &str) {
        let entry = self.touch(signature);
        entry.fixable = entry.fixable.saturating_add(1);
        let counts = entry.actions.entry(action.to_string()).or_default();
        counts.tries = counts.tries.saturating_add(1);
        counts.clears = counts.clears.saturating_add(1);
        self.append(&format!(
            r#"{{"sig":{},"action":{},"ok":true}}"#,
            quote(signature),
            quote(action)
        ));
    }

    /// Record that a job ended stuck on `signature` and nothing cleared it: one dead proof.
    pub fn record_dead(&mut self, signature: &str) {
        let entry = self.touch(signature);
        entry.dead = entry.dead.saturating_add(1);
        self.append(&format!(r#"{{"sig":{},"dead":true}}"#, quote(signature)));
    }

    /// The fixable proofs against `signature`; an unknown signature is zero.
    #[must_use]
    pub fn fixable(&self, signature: &str) -> u32 {
        self.entries.get(signature).map_or(0, |entry| entry.fixable)
    }

    /// The dead proofs against `signature`; an unknown signature is zero.
    #[must_use]
    pub fn dead(&self, signature: &str) -> u32 {
        self.entries.get(signature).map_or(0, |entry| entry.dead)
    }

    /// How often `action` was taken against `signature`.
    #[must_use]
    pub fn tries(&self, signature: &str, action: &str) -> u32 {
        self.counts(signature, action).0
    }

    /// How often `action` cleared `signature`.
    #[must_use]
    pub fn clears(&self, signature: &str, action: &str) -> u32 {
        self.counts(signature, action).1
    }

    /// The action with the highest posterior mean `(clears + 1) / (tries + 2)`, or `None`.
    ///
    /// The half-open smoothing term is the measurement's: it ranks a 1-of-1 above a 5-of-8 without
    /// letting a 1-of-1 outrank an action that simply has more to show. Actions below
    /// [`MIN_FIXABLE_PROOFS`] clears are **never** nominated — one lucky try is not proof, and
    /// nominating it is exactly what the threshold exists to stop.
    ///
    /// **Deterministic**: a posterior tie goes to the alphabetically-first action, because the
    /// underlying map iterates sorted. Two runs over the same evidence always name the same one.
    #[must_use]
    pub fn best_action(&self, signature: &str) -> Option<&str> {
        let actions = &self.entries.get(signature)?.actions;
        let mut best: Option<(&str, ActionCounts)> = None;
        for (name, counts) in actions {
            if counts.clears < MIN_FIXABLE_PROOFS {
                continue;
            }
            let challenger = (name.as_str(), *counts);
            if best.is_none_or(|incumbent| {
                better(
                    (challenger.1.tries, challenger.1.clears),
                    (incumbent.1.tries, incumbent.1.clears),
                )
            }) {
                best = Some(challenger);
            }
        }
        best.map(|(name, _)| name)
    }

    /// `(tries, clears)` for one action, zeroes when unknown.
    fn counts(&self, signature: &str, action: &str) -> (u32, u32) {
        self.entries
            .get(signature)
            .and_then(|entry| entry.actions.get(action))
            .map_or((0, 0), |counts| (counts.tries, counts.clears))
    }

    /// Get `signature`'s entry, marking it most recently used and evicting the oldest past the cap.
    ///
    /// Every *write* touches; a read does not, so a signature read on every decision but never
    /// proven cannot hold a slot against one that is actively recorded.
    fn touch(&mut self, signature: &str) -> &mut Entry {
        if self.entries.contains_key(signature) {
            if let Some(at) = self.order.iter().position(|key| key == signature) {
                self.order.remove(at);
            }
        } else {
            self.entries.insert(signature.to_string(), Entry::default());
        }
        self.order.push(signature.to_string());
        // Drain the front past the cap (`while`, because a replay can be arbitrarily long).
        while self.order.len() > EVIDENCE_KEYS {
            let evicted = self.order.remove(0);
            self.entries.remove(&evicted);
        }
        self.entries
            .get_mut(signature)
            .expect("just inserted or already present")
    }

    /// Replay the file into the map, dropping a truncated tail and any line that does not parse.
    fn replay(&mut self) {
        let Ok(body) = std::fs::read_to_string(&self.path) else {
            return;
        };
        for line in body.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                // A crash truncates bytes and therefore only the tail, but a store of counts can
                // lose a line anywhere without a wrong answer — so every unparseable line is
                // dropped rather than the file refused.
                continue;
            };
            let Some(signature) = value.get("sig").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let entry = self.touch(signature);
            if value.get("dead").and_then(serde_json::Value::as_bool) == Some(true) {
                entry.dead = entry.dead.saturating_add(1);
                continue;
            }
            let Some(action) = value.get("action").and_then(serde_json::Value::as_str) else {
                continue;
            };
            entry.fixable = entry.fixable.saturating_add(1);
            let counts = entry.actions.entry(action.to_string()).or_default();
            counts.tries = counts.tries.saturating_add(1);
            counts.clears = counts.clears.saturating_add(1);
        }
    }

    /// Append one record. Fail-soft: an unwritable path costs the record and not the decision.
    fn append(&self, line: &str) {
        use std::io::Write as _;
        if let Some(parent) = self.path.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return;
            }
        }
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        // A crash can leave the previous record unterminated; a leading newline when the file does
        // not end in one keeps the two records apart instead of gluing them.
        let glue = match file.metadata() {
            Ok(meta) if meta.len() > 0 => !ends_with_newline(&self.path),
            _ => false,
        };
        let _ = file.write_all(if glue { &b"\n"[..] } else { &b""[..] });
        let _ = writeln!(file, "{line}");
    }
}

/// Whether the file at `path` already ends with a newline (and so needs no glue before an append).
fn ends_with_newline(path: &Path) -> bool {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return true;
    };
    if file.seek(SeekFrom::End(-1)).is_err() {
        return true;
    }
    let mut last = [0u8; 1];
    matches!(file.read_exact(&mut last), Ok(())) && last[0] == b'\n'
}

/// JSON-quote one field. Hand-rolled because the record shape is two keys and adding a `serde`
/// derive for it would be the only use.
fn quote(text: &str) -> String {
    serde_json::Value::String(text.to_string()).to_string()
}

/// Whether counts `challenger` beat `incumbent` on the posterior mean `(clears + 1) / (tries + 2)`.
///
/// Compared by cross-multiplication rather than float division so two large counts cannot tie on
/// rounding. Equals are NOT better here — the caller keeps the earlier (sorted-first) one.
fn better(challenger: (u32, u32), incumbent: (u32, u32)) -> bool {
    let (n_c, ok_c) = (u64::from(challenger.0), u64::from(challenger.1));
    let (n_i, ok_i) = (u64::from(incumbent.0), u64::from(incumbent.1));
    (ok_c + 1) * (n_i + 2) > (ok_i + 1) * (n_c + 2)
}

// ---------------------------------------------------------------------------------------------
// The decision.
// ---------------------------------------------------------------------------------------------

/// What the caller should do with the model's pick. Both acting arms carry the signature and the
/// directive so one `match` can log the evidence and inject the steer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopVerdict {
    /// The pick stands.
    Allow,
    /// The model gave up on a proven-fixable signature: inject `directive` and go on.
    RefuseStop {
        /// The signature that was proven fixable.
        signature: String,
        /// The fixable proofs behind the refusal.
        fixable: u32,
        /// The steer, to be injected verbatim.
        directive: String,
    },
    /// The model picked a real action that has never worked here: steer to the proven one.
    Swap {
        /// The signature the swap happened on.
        signature: String,
        /// The action the model picked.
        from: String,
        /// The proven action to take instead.
        to: String,
        /// How many times `from` had been tried on this signature without clearing it. Carried so
        /// the debug line states the evidence rather than naming two actions and leaving the reader
        /// to replay the store to find out why (#318 item 6).
        tries: u32,
        /// How many times `to` had cleared this signature. The other half of the same evidence.
        clears: u32,
        /// The steer, to be injected verbatim.
        directive: String,
    },
    /// Rule (1), the forced stop (#318 item 5, operator-approved): the signature is proven dead —
    /// at least [`MIN_DEAD_PROOFS`] dead proofs and no fixable proof — and the model picked a real
    /// action on it, so the caller ends the run (a give-up).
    ForceStop {
        /// The signature proven dead.
        signature: String,
        /// The dead proofs behind the verdict.
        dead: u32,
        /// The fixable proofs behind the verdict (always zero when this variant is returned).
        fixable: u32,
    },
}

/// The two rules of #318, as one decision. `picked_kind` is the model's own pick and
/// `tried` is `(action, tries, clears)` for this signature as the caller knows it.
///
/// Both rules require clean evidence in one direction, which is what `Allow` covers for everything
/// else — mixed evidence included, since a signature with any dead proof cannot be *proven* fixable
/// and one whose picked action has ever cleared has already been narrow enough.
///
/// The caller (piece B): filters exploration picks before calling, writes its own counters, and
/// passes the directive through verbatim.
#[must_use]
pub fn decide(
    evidence: &StopEvidence,
    signature: &str,
    picked_kind: &str,
    picked_action: &str,
    tried: &[(&str, u32, u32)],
) -> StopVerdict {
    let (picked_tries, picked_clears) = tried
        .iter()
        .find(|(action, _, _)| *action == picked_action)
        .map_or_else(
            || {
                (
                    evidence.tries(signature, picked_action),
                    evidence.clears(signature, picked_action),
                )
            },
            |(_, tries, clears)| (*tries, *clears),
        );

    // Rule (1), the forced stop (#318 item 5): a signature the evidence proves dead — at least
    // `MIN_DEAD_PROOFS` dead proofs and NOT ONE fixable proof — ends the run when the model picks
    // a real action on it. Evaluated before the give-up refusal and before the swap; the give-up
    // kind and an exploration pick are not real actions, so neither can force.
    if picked_kind != crate::reasoning::RECOVERY_STOP_KIND
        && crate::reasoning::RECOVERY_KINDS.contains(&picked_kind)
    {
        let dead = evidence.dead(signature);
        let fixable = evidence.fixable(signature);
        // Mixed evidence never forces: any fixable proof at all means the signature has been
        // cleared, so it is not proven dead.
        if dead >= MIN_DEAD_PROOFS && fixable == 0 {
            return StopVerdict::ForceStop {
                signature: signature.to_string(),
                dead,
                fixable,
            };
        }
    }

    if picked_kind == crate::reasoning::RECOVERY_STOP_KIND {
        let fixable = evidence.fixable(signature);
        // The mixed case is deliberate: `dead > 0` blocks the refusal (issue item 3, "no dead
        // proof"). The best action is also the target here, so an empty record is no refusal.
        if fixable < MIN_FIXABLE_PROOFS || evidence.dead(signature) > 0 {
            return StopVerdict::Allow;
        }
        let Some(best) = evidence.best_action(signature) else {
            return StopVerdict::Allow;
        };
        return StopVerdict::RefuseStop {
            signature: signature.to_string(),
            fixable,
            directive: format!(
                "Do not stop. This failure has been cleared {fixable} time(s) before and has never \
                 been a dead end. Take `{best}` — the action with the best record on it — and carry \
                 on."
            ),
        };
    }

    // An EXPLORATION pick is code's own experiment, not an action with a record, so there is
    // nothing to swap away from and nothing that could have cleared this signature. Skipped here
    // rather than at the caller so every caller inherits it.
    if !crate::reasoning::RECOVERY_KINDS.contains(&picked_kind) {
        return StopVerdict::Allow;
    }
    // The swap: the picked action has been tried and never worked, and something else has.
    if picked_tries < MIN_SWAP_TRIES || picked_clears > 0 {
        return StopVerdict::Allow;
    }
    let mut candidates: Vec<(&str, u32, u32)> = tried
        .iter()
        .copied()
        .filter(|(action, _, clears)| *action != picked_action && *clears >= MIN_FIXABLE_PROOFS)
        .collect();
    // Sorted so the posterior tie-break is the same on every run (see `best_action`).
    candidates.sort_by(|left, right| left.0.cmp(right.0));
    let mut best: Option<(&str, u32, u32)> = None;
    for candidate in candidates {
        if best
            .is_none_or(|incumbent| better((candidate.1, candidate.2), (incumbent.1, incumbent.2)))
        {
            best = Some(candidate);
        }
    }
    let Some((to, _, clears)) = best else {
        return StopVerdict::Allow;
    };
    StopVerdict::Swap {
        signature: signature.to_string(),
        from: picked_action.to_string(),
        to: to.to_string(),
        tries: picked_tries,
        clears,
        directive: format!(
            "`{picked_action}` has been tried {picked_tries} times on this failure and has never \
             cleared it, while `{to}` has cleared it {clears} times. Take `{to}` instead."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store on a per-test path under the temp dir.
    fn store(tag: &str) -> (StopEvidence, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "jack-318-stops-{tag}-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let path = root.join("stop-evidence.jsonl");
        (StopEvidence::open(&path), root)
    }

    #[test]
    fn the_same_failure_twice_gives_the_same_key() {
        let one = situation_signature("Bash", "Exit code 1: cargo build failed at src/lib.rs:12:3");
        let two = situation_signature("Bash", "Exit code 1: cargo build failed at src/lib.rs:12:3");
        assert_eq!(one, two);
    }

    #[test]
    fn a_different_failure_gives_a_different_key() {
        let compile = situation_signature("Bash", "error[E0308]: mismatched types");
        let missing = situation_signature("Bash", "error: no such file or directory");
        assert_ne!(compile, missing);
        // The tool is part of the key too: one failure under two tools is two stuck points.
        assert_ne!(
            situation_signature("Bash", "permission denied"),
            situation_signature("Read", "permission denied")
        );
    }

    #[test]
    fn paths_keep_only_the_basename() {
        let a = situation_signature("Read", "cannot open /work/alice/proj/src/main.rs");
        let b = situation_signature("Read", "cannot open /srv/other/lib/main.rs");
        assert_eq!(a, b);
        assert!(a.contains("main.rs"), "the basename is the signal: {a}");
        assert!(!a.contains("alice"), "the directory is stripped: {a}");
    }

    #[test]
    fn numbers_and_hashes_are_stripped() {
        let a = situation_signature(
            "Bash",
            "process 4242 died after 1500ms; revision 3f9a1c2b7e",
        );
        let b = situation_signature("Bash", "process 7 died after 20ms; revision deadbee1234");
        assert_eq!(a, b);
        assert!(!a.contains("4242") && !a.contains("3f9a1c2b7e"), "{a}");
        // The class words survive the strip, which is what makes the key worth anything.
        assert!(a.contains("process") && a.contains("died"), "{a}");
    }

    #[test]
    fn line_and_column_are_stripped_with_the_path() {
        let a = situation_signature("Bash", "unused variable at src/x.rs:12:3");
        let b = situation_signature("Bash", "unused variable at src/x.rs:400:9");
        assert_eq!(a, b);
        assert!(a.contains("x.rs"), "{a}");
    }

    #[test]
    fn an_all_letter_word_of_hash_length_is_kept() {
        // `deadbeef` is eight hex letters and no digit, so it is a word and not a hash.
        assert!(situation_signature("Read", "no deadbeef in use").contains("deadbeef"));
        // The same run WITH a digit is a hash and goes.
        assert!(!situation_signature("Read", "revision deadbeef0").contains("deadbeef"));
    }

    #[test]
    fn whitespace_and_case_fold() {
        assert_eq!(
            situation_signature("Bash", "Exit Code 1:  FAILED"),
            situation_signature("bash", "exit code 1:\tfailed")
        );
    }

    #[test]
    fn a_give_up_below_the_threshold_is_left_alone() {
        let (mut evidence, _root) = store("below");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "retry");
        assert_eq!(
            decide(&evidence, &sig, "stop", "", &[("retry", 1, 1)]),
            StopVerdict::Allow
        );
    }

    #[test]
    fn a_give_up_on_a_proven_fixable_signature_is_refused() {
        let (mut evidence, _root) = store("refuse");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "narrow");
        evidence.record_fixable(&sig, "narrow");
        let verdict = decide(&evidence, &sig, "stop", "", &[("narrow", 2, 2)]);
        let StopVerdict::RefuseStop {
            signature,
            fixable,
            directive,
        } = verdict
        else {
            panic!("a proven-fixable signature must refuse the give-up");
        };
        assert_eq!(signature, sig);
        assert_eq!(fixable, 2);
        assert!(
            directive.contains("narrow"),
            "names the action: {directive}"
        );
        assert!(
            directive.contains('2'),
            "names the proof count: {directive}"
        );
    }

    #[test]
    fn a_dead_proof_blocks_the_refusal() {
        let (mut evidence, _root) = store("mixed");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "retry");
        evidence.record_fixable(&sig, "retry");
        evidence.record_dead(&sig);
        assert_eq!(evidence.fixable(&sig), 2, "proven fixable");
        assert_eq!(evidence.dead(&sig), 1, "but also a dead end");
        assert_eq!(
            decide(&evidence, &sig, "stop", "", &[("retry", 2, 2)]),
            StopVerdict::Allow,
            "mixed evidence leaves the pick alone"
        );
    }

    #[test]
    fn a_forced_stop_needs_two_dead_proofs_and_no_fixable_proof() {
        let (mut evidence, _root) = store("force");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_dead(&sig);
        assert_eq!(
            decide(&evidence, &sig, "retry", "retry", &[("retry", 1, 0)]),
            StopVerdict::Allow,
            "one dead proof is one ended run, not a pattern"
        );
        evidence.record_dead(&sig);
        let verdict = decide(&evidence, &sig, "retry", "retry", &[("retry", 1, 0)]);
        let StopVerdict::ForceStop {
            signature,
            dead,
            fixable,
        } = verdict
        else {
            panic!("two dead proofs and no fixable proof must force the stop");
        };
        assert_eq!(signature, sig);
        assert_eq!(dead, 2);
        assert_eq!(fixable, 0);
    }

    #[test]
    fn mixed_evidence_never_forces_a_stop() {
        let (mut evidence, _root) = store("force-mixed");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_dead(&sig);
        evidence.record_dead(&sig);
        evidence.record_fixable(&sig, "narrow");
        assert_eq!(
            decide(&evidence, &sig, "retry", "retry", &[("retry", 1, 0)]),
            StopVerdict::Allow,
            "a signature that has ever cleared is not proven dead"
        );
    }

    #[test]
    fn a_give_up_or_exploration_pick_is_never_forced_to_a_stop() {
        let (mut evidence, _root) = store("force-pick");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_dead(&sig);
        evidence.record_dead(&sig);
        assert_eq!(
            decide(&evidence, &sig, "stop", "", &[]),
            StopVerdict::Allow,
            "the give-up kind is not a real action"
        );
        assert_eq!(
            decide(&evidence, &sig, "explore", "", &[]),
            StopVerdict::Allow,
            "an exploration pick is code's, not the model's"
        );
    }

    #[test]
    fn a_real_pick_on_a_proven_fixable_signature_is_left_alone() {
        let (mut evidence, _root) = store("real");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "retry");
        evidence.record_fixable(&sig, "retry");
        assert_eq!(
            decide(&evidence, &sig, "retry", "retry", &[("retry", 2, 2)]),
            StopVerdict::Allow,
            "the refusal rule is about the give-up pick only"
        );
    }

    #[test]
    fn the_swap_fires_and_picks_the_higher_posterior_mean() {
        let (mut evidence, _root) = store("swap");
        let sig = situation_signature("Bash", "error: broken pipe");
        for _ in 0..3 {
            evidence.record_fixable(&sig, "narrow");
        }
        for _ in 0..2 {
            evidence.record_fixable(&sig, "change-approach");
        }
        // `narrow` 3-of-3 beats `change-approach` 2-of-2 on the smoothed mean.
        let verdict = decide(
            &evidence,
            &sig,
            "retry",
            "retry",
            &[("retry", 4, 0), ("narrow", 3, 3), ("change-approach", 2, 2)],
        );
        let StopVerdict::Swap {
            from,
            to,
            tries,
            clears,
            ..
        } = verdict
        else {
            panic!("a dead action with a proven alternative must swap");
        };
        assert_eq!(from, "retry");
        assert_eq!(to, "narrow");
        // The counts travel with the verdict: the caller's log states the evidence, so a reader of
        // the trace can tell why without replaying the store (#318 item 6).
        assert_eq!(tries, 4);
        assert_eq!(clears, 3);
    }

    #[test]
    fn a_below_threshold_action_is_never_the_swap_target() {
        let (mut evidence, _root) = store("lowclear");
        let sig = situation_signature("Bash", "error: broken pipe");
        // One clear in one try (posterior 0.67) against a real 2-of-9 record (posterior 0.27):
        // the raw mean is higher but the proof threshold is not met.
        evidence.record_fixable(&sig, "lucky");
        for _ in 0..2 {
            evidence.record_fixable(&sig, "grind");
        }
        assert_eq!(
            decide(
                &evidence,
                &sig,
                "retry",
                "retry",
                &[("retry", 3, 0), ("lucky", 1, 1), ("grind", 9, 2)]
            ),
            StopVerdict::Swap {
                signature: sig.clone(),
                from: "retry".into(),
                to: "grind".into(),
                tries: 3,
                clears: 2,
                directive: "`retry` has been tried 3 times on this failure and has never cleared \
                            it, while `grind` has cleared it 2 times. Take `grind` instead."
                    .into(),
            }
        );
        assert_eq!(evidence.best_action(&sig), Some("grind"));
    }

    #[test]
    fn a_pick_that_has_cleared_once_is_not_swapped() {
        let (mut evidence, _root) = store("cleared");
        let sig = situation_signature("Bash", "error: broken pipe");
        for _ in 0..2 {
            evidence.record_fixable(&sig, "other");
        }
        assert_eq!(
            decide(
                &evidence,
                &sig,
                "retry",
                "retry",
                &[("retry", 5, 1), ("other", 2, 2)]
            ),
            StopVerdict::Allow
        );
    }

    #[test]
    fn a_pick_below_the_try_threshold_is_not_swapped() {
        let (mut evidence, _root) = store("fewtries");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "other");
        evidence.record_fixable(&sig, "other");
        assert_eq!(
            decide(
                &evidence,
                &sig,
                "retry",
                "retry",
                &[("retry", 2, 0), ("other", 2, 2)]
            ),
            StopVerdict::Allow
        );
    }

    #[test]
    fn the_tie_break_is_deterministic() {
        let (mut evidence, _root) = store("tie");
        let sig = situation_signature("Bash", "error: broken pipe");
        for action in ["beta", "alpha"] {
            evidence.record_fixable(&sig, action);
            evidence.record_fixable(&sig, action);
        }
        // Equal posteriors: the alphabetically-first action wins, every time.
        for _ in 0..5 {
            assert_eq!(evidence.best_action(&sig), Some("alpha"));
        }
        assert_eq!(
            decide(
                &evidence,
                &sig,
                "retry",
                "retry",
                &[("retry", 3, 0), ("beta", 2, 2), ("alpha", 2, 2)]
            ),
            StopVerdict::Swap {
                signature: sig.clone(),
                from: "retry".into(),
                to: "alpha".into(),
                tries: 3,
                clears: 2,
                directive: "`retry` has been tried 3 times on this failure and has never cleared \
                            it, while `alpha` has cleared it 2 times. Take `alpha` instead."
                    .into(),
            }
        );
    }

    #[test]
    fn no_evidence_allows_everything() {
        let (evidence, _root) = store("empty");
        let sig = situation_signature("Bash", "error: broken pipe");
        assert_eq!(evidence.best_action(&sig), None);
        assert_eq!(decide(&evidence, &sig, "stop", "", &[]), StopVerdict::Allow);
        assert_eq!(
            decide(&evidence, &sig, "retry", "retry", &[("retry", 9, 0)]),
            StopVerdict::Allow
        );
    }

    #[test]
    fn the_lru_evicts_at_the_cap_and_the_evicted_key_reads_zero() {
        let (mut evidence, _root) = store("lru");
        // The keys must differ in their LETTERS: a bare index normalises to the same `#` on every
        // one, so `failure 0` and `failure 1` would collide.
        let keys: Vec<String> = (0..=EVIDENCE_KEYS)
            .map(|index| situation_signature("Bash", &numeric_word(index)))
            .collect();
        assert_eq!(
            keys.iter().collect::<std::collections::HashSet<_>>().len(),
            keys.len(),
            "the fixture keys are distinct"
        );
        for key in &keys {
            evidence.record_fixable(key, "retry");
        }
        assert_eq!(evidence.fixable(&keys[0]), 0, "the oldest key was evicted");
        assert_eq!(evidence.fixable(&keys[1]), 1, "the next one survived");
        assert_eq!(
            evidence.fixable(&keys[EVIDENCE_KEYS]),
            1,
            "the newest is present"
        );

        // A re-touch promotes: recording the survivor at the cap's edge again evicts a neighbour
        // rather than the freshly touched key.
        evidence.record_fixable(&keys[1], "retry");
        evidence.record_fixable(&keys[2], "retry");
        assert_eq!(evidence.fixable(&keys[1]), 2, "a touched key is kept");
    }

    /// A word carrying `index` in letters, so two indices never normalise together.
    fn numeric_word(mut index: usize) -> String {
        let mut word = String::new();
        loop {
            word.insert(0, char::from(b'a' + (index % 26) as u8));
            index /= 26;
            if index == 0 {
                break;
            }
        }
        format!("failure {word} distinct")
    }

    #[test]
    fn evidence_round_trips_through_the_file() {
        let (mut evidence, root) = store("roundtrip");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "retry");
        evidence.record_fixable(&sig, "narrow");
        evidence.record_dead(&sig);
        let path = evidence.path().to_path_buf();

        let reopened = StopEvidence::open(&path);
        assert_eq!(reopened.fixable(&sig), 2);
        assert_eq!(reopened.dead(&sig), 1);
        assert_eq!(reopened.tries(&sig, "narrow"), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_truncated_tail_is_tolerated_and_does_not_poison_the_next_write() {
        let (mut evidence, root) = store("truncated");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "retry");
        let path = evidence.path().to_path_buf();
        // A crash leaves a half record with no newline.
        {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            file.write_all(br#"{"sig":"half"#).unwrap();
        }
        let mut reopened = StopEvidence::open(&path);
        assert_eq!(reopened.fixable(&sig), 1, "the whole record is kept");
        reopened.record_fixable(&sig, "retry");
        let again = StopEvidence::open(&path);
        assert_eq!(again.fixable(&sig), 2, "the new record reads back");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_directory_is_created_on_first_write() {
        let root = std::env::temp_dir().join(format!(
            "jack-318-nested-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let path = root.join("a").join("b").join("stop-evidence.jsonl");
        let mut evidence = StopEvidence::open(&path);
        evidence.record_dead("sig");
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_literal_give_up_kind_is_the_reasoning_one() {
        assert_eq!(crate::reasoning::RECOVERY_STOP_KIND, "stop");
        assert!(crate::reasoning::RECOVERY_KINDS.contains(&crate::reasoning::RECOVERY_STOP_KIND));
        // This port's refusal only fires on that exact word, so the two cannot drift apart.
        let (mut evidence, _root) = store("kind");
        let sig = situation_signature("Bash", "error: broken pipe");
        evidence.record_fixable(&sig, "retry");
        evidence.record_fixable(&sig, "retry");
        assert!(matches!(
            decide(
                &evidence,
                &sig,
                crate::reasoning::RECOVERY_STOP_KIND,
                "",
                &[]
            ),
            StopVerdict::RefuseStop { .. }
        ));
    }
}
