//! #708 layer 4 — Jack's self-repair, behind `JACK_SELF_HEAL` (default ON, opt out with an
//! explicit falsy value).
//!
//! Layers 1 to 3 made Jack *notice* a broken subsystem. This layer lets it fix the breakages where
//! the repair is unambiguous, reversible and entirely inside Jack's own state: a managed SAGE node
//! that Jack started and that has since died, a transcript store that has chunks but no vectors
//! while the dense tier is armed, and a managed judge engine the node provisioned that has stopped
//! answering.
//!
//! # The shape of the permission
//!
//! A self-healing agent is dangerous in proportion to what it may touch, so the permission here is
//! as small as the task allows and is spelled out as a list rather than described as a policy:
//!
//! * **A repair is tied to one check.** [`Repair::for_check`] is the whole allowlist: a check that
//!   is not named there is never acted on, however broken. Three repairs are permitted today — a
//!   managed node respawn, a managed-judge restart and a transcript-vector backfill — and each has
//!   its own test. As more are earned they are added here, one row at a time.
//! * **One attempt per cause, for the life of the process.** A node that dies, is respawned and
//!   dies again is a different problem from a node that was never up, and a loop of respawns would
//!   hide it. The cause's attempt is spent on the first try, win or lose ([`AlreadyTried`]).
//! * **Re-run the check to confirm.** A repair that reports success without re-observing is a claim,
//!   not a fix; [`Healed`] carries the check's result AFTER the repair, and the caller reports that.
//! * **Only Jack's own state.** The node's lifecycle is `sage_node`'s: it reads Jack's sentinel
//!   under its own data root and starts the binary from Jack's own install. Nothing here writes a
//!   config file, and nothing here deletes anything.
//!
//! Everything outside that allowlist stays a warning with the exact fix command, which is what
//! layers 1 to 3 already print.
//!
//! # Why the switch exists at all
//!
//! Starting a node is a visible, process-spawning act, so it needs a switch that can turn it off.
//! The default is ON — a fresh install repairs what layers 1 to 3 report — and an explicit falsy
//! value restores the older behaviour of only reporting. Once armed, the budget is **one attempt
//! per cause for the life of the process** — a "session" here is the process ([`ATTEMPTED`] is a
//! process-wide static), so a respawn that fails is not retried by a later turn in the same run.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use crate::vitals::{self, Check, Expectation, Level};

/// Jack's own knob for layer 4 (`JACK_SELF_HEAL`), **default on**.
pub const SELF_HEAL_KEYS: &[&str] = &["JACK_SELF_HEAL"];

/// How long the caller waits for the transcript-backfill worker's own report.
///
/// It deliberately exceeds the embedder's deadline (`jack_core::lesson_embed::EMBED_TIMEOUT`, 20s),
/// so in practice the worker always reports and this bound never fires — but a wedged embedder still
/// cannot hold the caller past it.
const BACKFILL_WAIT: Duration = Duration::from_secs(30);

/// Whether self-repair is armed in this process.
#[must_use]
pub fn armed() -> bool {
    armed_from(jack_config::env_first_set)
}

/// The pure, testable core of [`armed`]: the caller supplies the key getter, so no test mutates the
/// process environment.
///
/// The default is ON: an explicit falsy spelling is the opt-out, and an unset, empty or unrecognised
/// value stays on.
#[must_use]
pub fn armed_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    // #824: default ON, so an explicit falsy spelling is the opt-out. An unset, empty or
    // unrecognised value stays on.
    !get(SELF_HEAL_KEYS)
        .map(|value| falsy(&value))
        .unwrap_or(false)
}

/// The falsy spellings: anything else — including an absent knob — is ON.
fn falsy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// THE ALLOWLIST. Every repair Jack may perform, and the one check each is tied to.
///
/// This is deliberately a match and not a registry: a repair is added by editing this function and
/// nothing else, so "what may Jack do on its own" is answered by reading one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repair {
    /// A managed SAGE node that Jack started has died. Starting it again is the repair — the node is
    /// Jack's own process, its data is untouched, and `sage_node::ensure` already refuses to start
    /// one over a foreign brain or a live claim.
    RespawnManagedNode,
    /// The transcript store holds chunks with no vectors while the **dense tier is armed**. The
    /// repair embeds the vector-less rows through the tier's own write path
    /// (`jack_dynmem::set_vector`), which appends a superseding line rather than rewriting the
    /// store, so nothing is deleted and the sparse text is preserved.
    BackfillTranscriptVectors,
    /// A judge Jack's own node runs has stopped answering. The repair asks the **node's own**
    /// `start-ollama` route to start it again, so the engine lands in the node's scope (#603) and
    /// inherits the planned runner library (#505) — see `sage_node::restart_managed_judge`. Only the
    /// managed engine is repairable: an operator-named judge lives on a host this layer cannot
    /// reach, so `JACK_JUDGE_URL` stays advice.
    RestartManagedJudge,
}

impl Repair {
    /// The repair allowed for `check`, if any.
    ///
    /// `node-reachable`, `managed-judge` and `transcript-vectors` have one. A FAIL of any other
    /// check is reported, never touched: the embedder, the recall path, the operator's own judge and
    /// the binary identity all have remedies that depend on facts this layer cannot verify (which
    /// embedder the operator meant, which host their judge is on, whether a restart would lose
    /// work), so they stay advice.
    #[must_use]
    pub fn for_check(check: Expectation) -> Option<Self> {
        match check {
            Expectation::NodeReachable => Some(Self::RespawnManagedNode),
            Expectation::TranscriptVectors => Some(Self::BackfillTranscriptVectors),
            Expectation::ManagedJudgeAnswers => Some(Self::RestartManagedJudge),
            _ => None,
        }
    }

    /// The `(what, how)` pair the healed log line reports.
    #[must_use]
    fn describe(self) -> (&'static str, &'static str) {
        match self {
            Self::RespawnManagedNode => (
                "the managed SAGE node",
                "respawned a dead node via Jack's own node lifecycle",
            ),
            Self::BackfillTranscriptVectors => (
                "the transcript store's missing vectors",
                "backfilled them through the dense tier's own write path",
            ),
            Self::RestartManagedJudge => (
                "the managed judge",
                "started it again through the node's own start-ollama route",
            ),
        }
    }
}

/// What one heal attempt did — the value the caller reports.
///
/// Only the arms production actually distinguishes exist here: [`Outcome::CannotHeal`] is its own
/// arm rather than folded into `Disarmed`, because "you did not ask me to fix this" and "nothing is
/// permitted to fix this" are different facts and the operator acts differently on each.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// The switch is off: nothing was attempted and nothing is reported.
    Disarmed,
    /// The check failed, but no repair is permitted for it — it stays a warning with its fix line.
    CannotHeal(Expectation),
    /// This cause's one attempt was already spent in this session.
    AlreadyTried(Expectation),
    /// The repair ran and the check was re-run.
    Healed {
        /// The repair performed.
        repair: Repair,
        /// The check's result AFTER the repair — the evidence, not a claim.
        after: Check,
    },
    /// The repair ran (or refused to) and the check still FAILs.
    Attempted {
        /// The repair performed.
        repair: Repair,
        /// The check's result after the attempt.
        after: Check,
        /// Why the attempt did not succeed, when it said so itself.
        reason: Option<String>,
    },
}

/// The causes this session has already spent its one attempt on.
///
/// A session is a process here: the attempt budget is per process, matching "per session" in the
/// sense the layers above use (a startup pass and the in-session watch share one process).
static ATTEMPTED: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());

/// Take the one attempt for `check`, or report it as already spent.
///
/// The check id is the key, not the address: a node that moved and died again has the same cause.
fn take_attempt(check: Expectation) -> bool {
    let mut taken = ATTEMPTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    taken.insert(check.id())
}

/// Forget every attempt. Test-only, so one test cannot spend another's budget.
#[cfg(test)]
fn reset_attempts() {
    ATTEMPTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

/// Repair a failed check if — and only if — the allowlist names a repair for it.
///
/// `before` is the failing result the caller already observed, so the decision to act is made from
/// a measurement rather than a second guess. On [`Outcome::Healed`] and [`Outcome::Attempted`] the
/// carried [`Check`] is a **fresh** run of the same expectation after the repair.
#[must_use]
pub fn heal(check: Expectation, config_home: Option<&Path>) -> Outcome {
    if !armed() {
        return Outcome::Disarmed;
    }
    // A check with no allowlisted repair is never acted on: `heal_failures` leaves it exactly as it
    // was measured, with its own fix line. The arm is `CannotHeal`, NOT `Disarmed`, so a caller can
    // never confuse "you did not ask me to fix this" with "nothing is permitted to fix this".
    match Repair::for_check(check) {
        Some(repair) => heal_with(repair, config_home),
        None => Outcome::CannotHeal(check),
    }
}

/// Run one allowlisted repair and re-observe its check.
fn heal_with(repair: Repair, config_home: Option<&Path>) -> Outcome {
    let expectation = match repair {
        Repair::RespawnManagedNode => Expectation::NodeReachable,
        Repair::BackfillTranscriptVectors => Expectation::TranscriptVectors,
        Repair::RestartManagedJudge => Expectation::ManagedJudgeAnswers,
    };
    if !take_attempt(expectation) {
        return Outcome::AlreadyTried(expectation);
    }
    let (what, how) = repair.describe();
    let reason = match repair {
        Repair::RespawnManagedNode => start_managed_node(config_home).err(),
        // `Ok(written)` is spent here: the number is reported by the re-run's own evidence
        // ("N of M chunk(s) carry a vector"), so carrying it separately would be a second, weaker
        // copy of a fact the check already measured.
        Repair::BackfillTranscriptVectors => backfill_missing_vectors(config_home).err(),
        Repair::RestartManagedJudge => restart_managed_judge(config_home).err(),
    };
    // The confirmation is the point: the same check, run again, is the only thing that turns a
    // repair into a fix.
    let after = match repair {
        Repair::RespawnManagedNode => vitals::check_node_reachable(config_home),
        Repair::BackfillTranscriptVectors => vitals::check_transcript_vectors(config_home),
        Repair::RestartManagedJudge => vitals::check_managed_judge(config_home),
    };
    log_healed(what, how, reason.as_deref(), &after);
    if after.level == Level::Pass {
        Outcome::Healed { repair, after }
    } else {
        Outcome::Attempted {
            repair,
            after,
            reason,
        }
    }
}

/// Embed the transcript store's vector-less chunks through the dense tier's own write path.
///
/// # Background, rate-limited, bounded
///
/// The embedding runs on a named background thread (`jack-transcript-backfill`), not on the caller's
/// thread, and is **rate-limited twice over**: a hard cap of
/// `jack_core::transcript_dense::MAX_BACKFILL_INPUTS` chunks in **one** round trip, and the
/// one-attempt-per-cause budget (`ATTEMPTED`). A store with thousands of sparse rows therefore
/// converges over several armed runs instead of spending one long connection on a sweep, and a
/// wedged endpoint costs one bounded request.
///
/// # Why the caller still waits, briefly
///
/// "Background" cannot mean "fire and forget", because a repair the operator is told about has to be
/// a **confirmed** fix: [`log_healed`] reports the check's post-repair level, and reporting PASS
/// before a single vector is on disk would be the volunteered assurance the #217 rule forbids. So
/// the caller waits on the worker's own report, bounded by [`BACKFILL_WAIT`] — which exceeds the
/// embedder's own deadline (`jack_core::lesson_embed::EMBED_TIMEOUT`), so in practice the worker
/// always reports, and a wedged embedder still cannot hold the caller past that wait. On a timeout
/// the check is re-run anyway; it reports whatever is actually on disk, which is honest either way.
///
/// # Never on a turn path
///
/// [`heal_failures`] is called from the `jack vitals` subcommand (`main.rs`) and nowhere else; the
/// in-session `/vitals` (`interactive.rs`) calls `vitals::run_all()` and never heals. So no turn
/// reaches this function at all, and the bounded wait above can only ever be spent by an explicit
/// `jack vitals` invocation.
///
/// # Fail-open, and never silently
///
/// Every refusal is an `Err` naming what is missing, which the caller reports as the attempt's
/// reason (#322: a broken tier must not look like an empty store). A down embedder writes **nothing**
/// — `embed_batch` returns `None` and no `set_vector` runs — so a failed attempt leaves the store
/// byte-identical. Nothing here deletes anything: `set_vector` appends a superseding line and leaves
/// the sparse row's text in place.
fn backfill_missing_vectors(config_home: Option<&Path>) -> Result<usize, String> {
    use jack_core::transcript_dense::{dense_enabled, TranscriptDense, MAX_BACKFILL_INPUTS};

    let Some(home) = config_home else {
        return Err("no config home could be resolved".to_string());
    };
    // Name the real blocker instead of attempting and failing. With the tier off, every write stays
    // sparse by design, so there is no vector to produce no matter how healthy the embedder is — the
    // check's own fix line already says so, and attempting here would spend the one attempt on a
    // cause the operator has not enabled.
    if !dense_enabled() {
        return Err(
            "JACK_TRANSCRIPT_DENSE is off, so the store writes no vectors and there is nothing to \
             backfill from; arming the tier is the fix, not a repair"
                .to_string(),
        );
    }
    let Some(tier) = TranscriptDense::from_env() else {
        return Err(
            "the dense tier is armed but JACK_EMBED_URL/JACK_EMBED_MODEL do not resolve, so no \
             vector can be produced"
                .to_string(),
        );
    };

    // The worker owns the store, the tier and the batch: the open, the read-back of each row's text
    // and the appends all happen off the caller's thread, so even a large store's load costs the
    // caller nothing.
    let dir = home.join("dynmem");
    let (tx, rx) = std::sync::mpsc::channel::<Result<usize, String>>();
    let spawned = std::thread::Builder::new()
        .name("jack-transcript-backfill".to_string())
        .spawn(move || {
            let _ = tx.send(backfill_into_store(&dir, &tier, MAX_BACKFILL_INPUTS));
        });
    if let Err(err) = spawned {
        return Err(format!("could not start the backfill worker: {err}"));
    }
    match rx.recv_timeout(BACKFILL_WAIT) {
        Ok(outcome) => outcome,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "the backfill worker did not report within {}s; it may still be writing",
            BACKFILL_WAIT.as_secs()
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("the backfill worker stopped without reporting".to_string())
        }
    }
}

/// The worker's body: pick the vector-less rows, embed them, and append each vector.
///
/// Split from [`backfill_missing_vectors`] so the spawned closure is one call and the borrow dance
/// below stays readable.
///
/// A row whose text cannot be read back is skipped rather than failed: it cannot be embedded, and
/// skipping it is honest — the check keeps counting it as vector-less, so the run still reports the
/// shortfall instead of claiming a store it did not repair.
fn backfill_into_store(
    dir: &Path,
    tier: &jack_core::transcript_dense::TranscriptDense,
    max_inputs: usize,
) -> Result<usize, String> {
    let mut store = jack_dynmem::open_vector_store(dir);

    // Collect FIRST, then write: `set_vector` needs `&mut store` while the text is read through
    // `&store`, so the two borrows cannot be interleaved.
    let mut pending: Vec<(String, String)> = Vec::new();
    for chunk in &store.chunks {
        if !chunk.vec.is_empty() {
            continue;
        }
        let Some(text) = store.text(chunk) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        pending.push((chunk.id.clone(), text.into_owned()));
        if pending.len() >= max_inputs {
            break;
        }
    }
    if pending.is_empty() {
        return Err(format!(
            "no embeddable vector-less chunk in the store at {}",
            dir.join("chunks.jsonl").display()
        ));
    }

    let texts: Vec<String> = pending.iter().map(|(_, text)| text.clone()).collect();
    // A down or misbehaving embedder yields `None` here, and the `?`-style early return is what makes
    // the attempt fail-open: no `set_vector` below ever runs, so the store is left untouched.
    let vectors = tier.embed_batch(&texts).ok_or_else(|| {
        format!(
            "the embedder did not answer with a usable vector per chunk for {} chunk(s), so \
             nothing was written",
            texts.len()
        )
    })?;

    let mut written = 0usize;
    for ((id, _), vector) in pending.iter().zip(vectors.iter()) {
        match jack_dynmem::set_vector(&mut store, id, vector, tier.model()) {
            Ok(true) => written += 1,
            // The store moved on between the open and this write. Not an error: the row is simply
            // gone, which is the no-op `set_vector` documents.
            Ok(false) => {}
            Err(err) => {
                return Err(format!("could not persist a vector for chunk {id}: {err}"));
            }
        }
    }
    Ok(written)
}

/// Start the managed node through Jack's own lifecycle. `Err` names why it refused or failed.
///
/// This is `sage_node::ensure`, the same call a session makes: it already holds the start lock,
/// refuses a foreign brain on Jack's address, reaps a stale sentinel under the pid+starttime
/// identity rule, and starts only Jack's own binary. Reaching around it here would be a second,
/// weaker copy of all of that.
fn start_managed_node(config_home: Option<&Path>) -> Result<(), String> {
    let home = match config_home {
        Some(home) => home.join("sage"),
        None => return Err("no config home could be resolved".to_string()),
    };
    // Refuse before spawning if there is no node to start: `ensure` would fail with a less specific
    // message, and a missing binary is advice ("run install.sh"), not a repair.
    if !node_binary_present(&home) {
        return Err(format!(
            "no sage-gui to start: expected {} (or set JACK_SAGE_BIN, or run install.sh)",
            home.join("bin").join("sage-gui").display()
        ));
    }
    crate::sage_node::ensure().map(|_| ())
}

/// Restart the managed judge through the NODE's own route, and record where it came back.
///
/// The address asked is the node's, not the judge's: the route belongs to the node (`sage_node`),
/// which is what places the engine in the node's scope (#603) and hands it the planned runner
/// library (#505). Jack never spawns the engine itself, so this cannot place a judge inside the
/// session diagnosing it.
fn restart_managed_judge(config_home: Option<&Path>) -> Result<(), String> {
    let home = match config_home {
        Some(home) => home.join("sage"),
        None => return Err("no config home could be resolved".to_string()),
    };
    let Some(addr) = vitals::managed_node_addr(&home) else {
        return Err(format!(
            "no managed node address is recorded at {} — there is no route to ask",
            home.join("jack-node.json").display()
        ));
    };
    let url = crate::sage_node::restart_managed_judge(&addr)?;
    // Seed the confirming re-run with the endpoint the route REPORTED: the sentinel still names the
    // engine that died, so without this the re-check would probe the dead address and report a judge
    // this process just restarted as still down.
    vitals::record_managed_judge_url(&addr, &url);
    Ok(())
}

/// Is there a node binary Jack could start? Mirrors `sage_node`'s own search order.
fn node_binary_present(sage_home: &Path) -> bool {
    if let Ok(p) = std::env::var("JACK_SAGE_BIN") {
        if !p.trim().is_empty() {
            return Path::new(p.trim()).is_file();
        }
    }
    if sage_home.join("bin").join("sage-gui").is_file() {
        return true;
    }
    node_on_path()
}

/// Is `sage-gui` on `PATH`?
fn node_on_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join("sage-gui").is_file())
}

/// The `vitals: healed …` line (#708's naming), printed unless a test owns this process.
///
/// It names what was healed, HOW, and the check's result afterwards — a heal line that reported only
/// its own success would be the volunteered assurance the repo's #217 rule forbids, and the same
/// shape layer 3 uses for its one-line-per-cause notices.
fn log_healed(what: &str, how: &str, reason: Option<&str>, after: &Check) {
    let mut line = format!(
        "vitals: healed {} ({how}) — {} is now {}",
        what,
        after.expectation.id(),
        after.level.label()
    );
    if after.level != Level::Pass {
        line.push_str(&format!(": {}", after.evidence));
    }
    if let Some(reason) = reason {
        line.push_str(&format!("\n        attempt failed: {reason}"));
    }
    if !crate::sage_node::screen_owned() {
        eprintln!("{line}");
    }
    jack_provider::debug::log(&line);
}

/// Heal every FAILed check in `checks`, returning the results with any repaired one replaced.
///
/// The returned vector is what the caller REPORTS, so a repaired check is reported at its
/// post-repair level: claiming FAIL after a successful repair is as wrong as claiming PASS without
/// one. The order of the registry is preserved. A FAIL whose check has no allowlisted repair is
/// returned untouched, carrying its own fix line.
///
/// `config_home` is the value `vitals` already resolved, so the repair and its confirmation read the
/// same directory as the check that failed.
#[must_use]
pub fn heal_failures(checks: Vec<Check>, config_home: Option<&Path>) -> Vec<Check> {
    if !armed() {
        return checks;
    }
    checks
        .into_iter()
        .map(|check| {
            if check.level != Level::Fail || Repair::for_check(check.expectation).is_none() {
                return check;
            }
            // Every arm names its own fact, and every payload is READ here rather than carried
            // dead: the debug sink is where a report-only run (no terminal) still leaves a
            // machine-readable trace of what layer 4 decided, which is the only witness there is
            // on a fleet lane. `log_healed` already printed the operator-facing line.
            match heal(check.expectation, config_home) {
                Outcome::Healed { repair, after } => {
                    jack_provider::debug::log(&format!(
                        "vitals: repair {repair:?} healed {} — it now reads {}",
                        after.expectation.id(),
                        after.level.label()
                    ));
                    after
                }
                Outcome::Attempted {
                    repair,
                    after,
                    reason,
                } => {
                    jack_provider::debug::log(&format!(
                        "vitals: repair {repair:?} did not heal {} (still {}): {}",
                        after.expectation.id(),
                        after.level.label(),
                        reason.as_deref().unwrap_or("the attempt gave no reason")
                    ));
                    after
                }
                Outcome::CannotHeal(expectation) => {
                    jack_provider::debug::log(&format!(
                        "vitals: no repair is permitted for {}; it stays a warning",
                        expectation.id()
                    ));
                    check
                }
                Outcome::AlreadyTried(expectation) => {
                    jack_provider::debug::log(&format!(
                        "vitals: the one attempt for {} was already spent this session",
                        expectation.id()
                    ));
                    check
                }
                Outcome::Disarmed => check,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialises the tests that share the process-wide [`ATTEMPTED`] set.
    ///
    /// [`reset_attempts`] clears that set for the WHOLE process, but libtest runs these tests as
    /// parallel threads in one process. `a_check_outside_the_allowlist_is_reported_not_acted_on`
    /// resets it unconditionally, before its own `armed()` early return, so it can clear the set
    /// between another test's first and second take and make the second look like a first — the
    /// `a_cause_gets_one_attempt_per_session` panic. Poison is recovered rather than unwrapped,
    /// matching `take_attempt`, so one panicking test cannot fail the others.
    static ATTEMPT_SERIAL: Mutex<()> = Mutex::new(());

    /// Hold the attempt-set serial lock for the calling test's duration.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        ATTEMPT_SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A key getter over a fixed list, so no test touches the process environment.
    ///
    /// The pairs are OWNED rather than `&'static`: the call sites build them from a loop variable,
    /// so a borrowed slice could not outlive the `assert!` and the closure would not be `'static`.
    fn getter(pairs: Vec<(&'static str, &'static str)>) -> impl Fn(&[&str]) -> Option<String> {
        move |keys: &[&str]| {
            pairs
                .iter()
                .find(|(name, _)| keys.contains(name))
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn the_switch_is_on_unless_explicitly_disarmed() {
        // #824: the default is ON, so an absent, empty, whitespace or unrecognised knob stays armed
        // and only an explicit falsy spelling turns layer 4 off.
        for spelling in ["", "  ", "unrecognised"] {
            assert!(
                armed_from(getter(vec![("JACK_SELF_HEAL", spelling)])),
                "{spelling:?} must leave layer 4 armed"
            );
        }
        for spelling in ["0", "false", "FALSE", "no", "off", " off "] {
            assert!(
                !armed_from(getter(vec![("JACK_SELF_HEAL", spelling)])),
                "{spelling:?} must disarm layer 4"
            );
        }
        assert!(
            armed_from(getter(Vec::new())),
            "an absent knob must be armed by default"
        );
    }

    #[test]
    fn the_affirmative_spellings_stay_armed() {
        for spelling in ["1", "true", "TRUE", "yes", "on", " on "] {
            assert!(
                armed_from(getter(vec![("JACK_SELF_HEAL", spelling)])),
                "{spelling:?} must arm layer 4"
            );
        }
    }

    #[test]
    fn the_allowlist_names_exactly_three_repairs() {
        // The budget is a feature, not a gap: this test is the tripwire for a repair added without
        // its own test and its own reason.
        assert_eq!(
            Repair::for_check(Expectation::NodeReachable),
            Some(Repair::RespawnManagedNode)
        );
        assert_eq!(
            Repair::for_check(Expectation::TranscriptVectors),
            Some(Repair::BackfillTranscriptVectors)
        );
        assert_eq!(
            Repair::for_check(Expectation::ManagedJudgeAnswers),
            Some(Repair::RestartManagedJudge)
        );
        for other in [
            Expectation::EmbedderAnswers,
            Expectation::RecallNotDegraded,
            Expectation::JudgeOffHost,
            Expectation::BinaryNotReplaced,
        ] {
            assert_eq!(
                Repair::for_check(other),
                None,
                "{} must stay a warning, never an action",
                other.id()
            );
        }
    }

    #[test]
    fn a_cause_gets_one_attempt_per_session() {
        let _serial = serial();
        reset_attempts();
        assert!(
            take_attempt(Expectation::NodeReachable),
            "the first attempt"
        );
        assert!(
            !take_attempt(Expectation::NodeReachable),
            "the second attempt for the same cause must be refused"
        );
        assert!(
            take_attempt(Expectation::TranscriptVectors),
            "a DIFFERENT cause has its own budget"
        );
        reset_attempts();
    }

    #[test]
    fn a_disarmed_run_never_acts() {
        // `armed()` reads the real environment; a CI run has the switch off unless it sets it, and
        // this test asserts the disarmed contract without mutating it.
        if armed() {
            return;
        }
        assert!(matches!(
            heal(Expectation::NodeReachable, None),
            Outcome::Disarmed
        ));
    }

    #[test]
    fn a_check_outside_the_allowlist_is_reported_not_acted_on() {
        let _serial = serial();
        reset_attempts();
        assert_eq!(
            Repair::for_check(Expectation::BinaryNotReplaced),
            None,
            "the binary check is advice only"
        );
        if !armed() {
            return;
        }
        assert!(
            matches!(
                heal(Expectation::BinaryNotReplaced, None),
                Outcome::CannotHeal(Expectation::BinaryNotReplaced)
            ),
            "an armed run must still refuse a check outside the allowlist"
        );
    }

    #[test]
    fn a_closed_switch_returns_the_report_untouched() {
        if armed() {
            return;
        }
        let checks = vec![Check {
            expectation: Expectation::NodeReachable,
            level: Level::Fail,
            evidence: "down".to_string(),
            fix: None,
        }];
        let healed = heal_failures(checks, None);
        assert_eq!(healed.len(), 1);
        assert_eq!(
            healed[0].level,
            Level::Fail,
            "a disarmed run changes nothing"
        );
    }
}
