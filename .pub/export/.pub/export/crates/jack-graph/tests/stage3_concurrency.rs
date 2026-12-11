//! Stage 3 (#612) — the evidence for the parallel-worker acceptance criterion: *N workers claim
//! disjoint subtasks through the CAS with no double execution under a concurrency test.*
//!
//! The claims layer already carries a unit test that one subtask claimed by many threads has
//! exactly one winner. That is a different property: it shows the CAS refuses a second creation.
//! This file shows what the parallel pool needs to be true of the *system* — that a board of
//! subtasks contested by many workers at the same moment is executed exactly once per subtask,
//! that the claim is the only thing deciding who runs, that a live lease is decided by the store's
//! clock rather than by whichever worker is asking, and that the two retry classes stay attached
//! to their own subtask. Each test below is one of those, and each fails for a reason a reader can
//! name.
//!
//! ## Why an execution marker, when the claim file already says who holds the row
//!
//! The claim is the subject under test, so a verdict read back from the claim would be the subject
//! certifying itself: a store whose exclusive create silently became an ordinary write would still
//! report one holder while two workers were both inside the critical section. The marker is a plain
//! in-process counter that a winning worker bumps **after** it has been let in, so exactly-once has
//! to be demonstrated by the work rather than asserted by the lock. The markers and the claim files
//! are separate data structures on purpose, and the final assertions are made against the markers.
//!
//! ## Why the leases are handed back only after every worker has finished attempting
//!
//! Releasing a claim makes the row claimable again, and the claim store cannot tell a *finished* row
//! from an *abandoned* one — telling those apart is [`NodeState`]'s job, not the CAS's. So a worker
//! that released each subtask the instant it finished would re-offer completed work to a peer that
//! had not reached that row yet, and that peer would win it and execute it a second time. That is
//! the store doing exactly what it says, not a CAS defect, and a test shaped that way would go red
//! on a slow run for a reason with nothing to do with the property under test. So each worker hands
//! its leases back to the test thread, which releases them once every worker has joined. The window
//! actually being measured — many workers attempting the *same* row at the *same* moment — is
//! untouched, and it is the only window in which a broken CAS can produce a second execution.
//!
//! The store's clock is frozen at one instant for the same reason: with no heartbeat and no sweep
//! there is nothing that could expire a lease mid-run, so the test never depends on how long the run
//! took.
//!
//! ## Why a yield inside the critical section
//!
//! A broken CAS given no window passes by luck: the loser is refused only because the winner had
//! already released before the loser asked. So a winner holds the row across a handful of
//! `thread::yield_now()` points — a scheduler yield, never a sleep, so nothing here depends on how
//! fast the machine is, only on the fact that other workers really do get to run while the lease is
//! nominally held.
//!
//! ## Why no test reads a clock
//!
//! Every store operation in this crate takes `now_ms` from the caller, and nothing in the module
//! reads the system clock (`claims.rs`, module doc). These tests drive time by passing larger
//! numbers, so lease expiry is exercised at a resolution a sleep could never give — the instant
//! before expiry and the instant of it — and a busy CI machine cannot make a result flaky. There is
//! deliberately not one `sleep` in this file.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use jack_graph::claims::{
    retry_state_for, ClaimError, Claims, Failure, Lease, DEFAULT_HEARTBEAT_MS, DEFAULT_LEASE_MS,
};
use jack_graph::{Graph, GraphEvent, NodeKind, NodeState};

/// How many workers race. Four is the least that can produce real contention; eight keeps every
/// attempt contested on a small board while still fitting the core count of a slow runner — and the
/// yield points make the race real on a single core too.
const WORKERS: usize = 8;

/// How many subtasks the workers divide between them. Comfortably more than the worker count, so
/// most wins land while some other worker is mid-critical-section rather than at a quiet edge.
const SUBTASKS: usize = 32;

/// How many scheduling yields the winner takes while it holds the row. Enough for a peer to get in
/// if the exclusive create is not exclusive; few enough that 32 wins stay instant.
const YIELD_ROUNDS: usize = 8;

/// The store instant every claim in the exactly-once test is taken at. One fixed value, passed by
/// every worker: nothing is meant to expire there, and a single store time keeps the result
/// independent of which thread reached `claim` first.
const STORE_NOW_MS: u64 = 1_000_000;

/// A temp directory owned by one test, removed when the test ends.
///
/// Per-test and cleaned up rather than a shared fixed path: these tests spawn threads and assert on
/// the *contents* of a claim directory (exactly one file, then none), so a path two tests shared —
/// or a leftover directory from an earlier run — would decide the verdict instead of the code.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("jack-stage3-{tag}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch directory");
        Self { dir }
    }

    /// A claim store inside this scratch directory. A test that needs two independent stores (so
    /// two clocks can be driven separately) asks for two; they never see each other's files.
    fn claims(&self, name: &str) -> Claims {
        Claims::new(self.dir.join(name))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.dir).ok();
    }
}

/// The `*.json` claim files currently on disk, sorted — the filesystem's own answer to "how many
/// holders are there", independent of what the API returns.
fn json_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".json"))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

/// **The acceptance criterion.** N workers sweep the same board of subtasks; every subtask is
/// executed exactly once.
///
/// The shape is part of the assertion. A worker that loses the CAS moves on to the next row rather
/// than retrying the one it lost — a retry loop is precisely what lets a broken CAS hide, because
/// two workers "retrying" would each eventually win and the second execution would read as ordinary
/// scheduling instead of as a defect. So each worker makes exactly one attempt per row: 8 workers
/// over 32 rows make 256 attempts, exactly 32 of which can win and 224 of which must have been
/// refused. The attempt arithmetic at the end is therefore itself a check that the store, and not
/// the test, decided who ran.
#[test]
fn every_subtask_executes_exactly_once_when_every_worker_races_for_it() {
    let scratch = Scratch::new("exactly-once");
    let claims = scratch.claims("claims");
    let subtasks: Arc<Vec<String>> = Arc::new((0..SUBTASKS).map(|i| format!("s{i:02}")).collect());

    // The execution markers. Deliberately NOT derived from a lease or from a claim file: this is
    // the record of work having been done, kept where the claim API cannot reach it.
    let executed: Arc<Mutex<BTreeMap<String, usize>>> = Arc::new(Mutex::new(BTreeMap::new()));
    // Wins and refusals, counted separately, so the test can state that the attempts add up rather
    // than leave the reader to infer that they do.
    let wins = Arc::new(AtomicUsize::new(0));
    let refusals = Arc::new(AtomicUsize::new(0));

    // Every thread waits on this before its first attempt, so the attempts actually overlap instead
    // of the quickest worker finishing its sweep while the rest are still starting. It is
    // scheduling synchronisation, not timing: nothing here measures a duration.
    let start = Arc::new(Barrier::new(WORKERS));

    let mut handles = Vec::with_capacity(WORKERS);
    for worker in 0..WORKERS {
        let claims = claims.clone();
        let subtasks = Arc::clone(&subtasks);
        let executed = Arc::clone(&executed);
        let wins = Arc::clone(&wins);
        let refusals = Arc::clone(&refusals);
        let start = Arc::clone(&start);
        // Each worker RETURNS the rows it holds instead of releasing them itself. Two reasons: a
        // release must not happen while a peer could still attempt the row (see the module doc), and
        // a worker that fails an assertion must fail the test rather than leave its peers waiting on
        // each other, so the hand-back is a join result and not a barrier.
        handles.push(thread::spawn(move || {
            let mut held: Vec<(String, Lease)> = Vec::with_capacity(SUBTASKS);
            start.wait();
            // A rotated order, so worker 0 starts at s00 and worker 1 at s01: the workers meet on
            // the same rows early instead of neatly partitioning the board between themselves.
            for id in subtasks.iter().cycle().skip(worker).take(subtasks.len()) {
                match claims.claim(id, STORE_NOW_MS, DEFAULT_LEASE_MS) {
                    Ok(lease) => {
                        wins.fetch_add(1, Ordering::Relaxed);
                        // The critical section. The yields are what give a second claimant the
                        // chance to be let in if the exclusive create is not exclusive.
                        for _ in 0..YIELD_ROUNDS {
                            thread::yield_now();
                        }
                        // The store must still name this worker as the holder while it works. If a
                        // peer got in, this is where the test sees it — before a marker is bumped.
                        assert!(
                            claims.holds(id, &lease.token).expect("read the claim"),
                            "`{id}` was taken from its holder {} mid-execution: the CAS let a \
                             second worker in",
                            lease.token
                        );
                        let seen = {
                            let mut executed = executed.lock().expect("marker lock");
                            let slot = executed.entry(id.to_string()).or_insert(0);
                            *slot += 1;
                            *slot
                        };
                        assert_eq!(
                            seen, 1,
                            "`{id}` was executed {seen} times: the CAS let two workers hold the \
                             same subtask"
                        );
                        for _ in 0..YIELD_ROUNDS {
                            thread::yield_now();
                        }
                        held.push((id.to_string(), lease));
                    }
                    // Ordinary, and not a fault: someone else won this row. Move on.
                    Err(ClaimError::AlreadyClaimed { .. }) => {
                        refusals.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(other) => panic!("`{id}`: unexpected claim error: {other}"),
                }
            }
            // Hand the rows back rather than releasing them here: the test thread releases them
            // once every worker has joined (see the module doc), and a worker that hits an
            // assertion fails the test through its join result instead of leaving its peers
            // waiting on a barrier that will never be met.
            held
        }));
    }
    let mut held: Vec<(String, Lease)> = Vec::new();
    for handle in handles {
        held.extend(handle.join().expect("a worker thread panicked"));
    }
    // Every worker has finished attempting every row, so nothing can re-offer a released row to a
    // peer in this run.
    for (id, lease) in &held {
        claims
            .release(id, &lease.token)
            .expect("a holder must be able to release its own lease");
    }

    let executed = executed.lock().expect("marker lock");
    // Exactly-once, per subtask — not "at least one", which a CAS that admits two workers would
    // still satisfy.
    for id in subtasks.iter() {
        assert_eq!(
            executed.get(id).copied(),
            Some(1),
            "`{id}` must be executed exactly once; the markers say {:?}",
            executed.get(id)
        );
    }
    // …and nothing outside the board was executed. `get` above would also be satisfied if a stray
    // id appeared alongside the board, so the SET is asserted, not only its rows.
    assert_eq!(
        executed.len(),
        SUBTASKS,
        "the markers name a different set of subtasks than the board: {:?}",
        executed.keys().collect::<Vec<_>>()
    );
    // The totals agree by three independent routes: one marker per subtask, one marker per won
    // claim, and every attempt that did not win accounted for as a refusal.
    let total: usize = executed.values().sum();
    assert_eq!(
        total, SUBTASKS,
        "the total marker count must be the board size"
    );
    assert_eq!(
        wins.load(Ordering::Relaxed),
        SUBTASKS,
        "one win per subtask, no more and no fewer"
    );
    assert_eq!(
        refusals.load(Ordering::Relaxed),
        WORKERS * SUBTASKS - SUBTASKS,
        "every attempt that did not win must be refused by the CAS — contention really happened"
    );
    // The workers retired cleanly, so the store is empty again.
    assert!(
        json_files(claims.dir()).is_empty(),
        "every claim must be released on retirement: {:?}",
        json_files(claims.dir())
    );
}

/// **The CAS is the lock.** Every worker claims the *same* subtask, released together by a barrier,
/// and exactly one gets the lease.
///
/// The losers are given no retry loop and no second attempt on purpose: a loop would let a store
/// that handed out two leases still end with a single winner, which is the defect this test exists
/// to catch. One attempt each, and the losers' only job is to be refused. The verdict is then taken
/// three ways — how many leases were returned, how many refusals were `AlreadyClaimed`, and how
/// many claim files the directory holds — so it cannot come from a single reading.
#[test]
fn the_cas_is_the_lock_when_every_worker_claims_the_same_subtask_at_once() {
    let scratch = Scratch::new("cas-race");
    let claims = scratch.claims("claims");
    let subtask = "contended";
    let start = Arc::new(Barrier::new(WORKERS));

    let mut handles = Vec::with_capacity(WORKERS);
    for _ in 0..WORKERS {
        let claims = claims.clone();
        let start = Arc::clone(&start);
        handles.push(thread::spawn(move || {
            start.wait();
            claims.claim(subtask, STORE_NOW_MS, DEFAULT_LEASE_MS)
        }));
    }
    let outcomes: Vec<Result<Lease, ClaimError>> = handles
        .into_iter()
        .map(|handle| handle.join().expect("claiming thread"))
        .collect();

    let winners: Vec<&Lease> = outcomes.iter().filter_map(|o| o.as_ref().ok()).collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one worker may win `{subtask}`; {} did",
        winners.len()
    );
    let winner = winners[0];

    let mut refused = 0usize;
    for outcome in &outcomes {
        if let Err(err) = outcome {
            match err {
                ClaimError::AlreadyClaimed {
                    subtask: named,
                    holder,
                } => {
                    assert_eq!(
                        named, subtask,
                        "the refusal must name the contended subtask"
                    );
                    // A loser may read the file before the winner has written it, so `holder` is
                    // allowed to be absent — but it may never name a token that did not win, which
                    // would mean the store believed in a holder outside the race.
                    if let Some(holder) = holder {
                        assert_eq!(
                            holder.token, winner.token,
                            "a refused claimant saw a holder that did not win the race"
                        );
                    }
                    refused += 1;
                }
                other => panic!("a lost CAS must be `AlreadyClaimed`, not {other}"),
            }
        }
    }
    assert_eq!(
        refused,
        WORKERS - 1,
        "every other worker must be refused: {refused} of {}",
        WORKERS - 1
    );

    // The filesystem is the third witness: one claim row exists — not zero (a store that refused
    // everybody) and not two (a store that let a second worker in).
    assert_eq!(
        json_files(claims.dir()),
        vec![format!("{subtask}.json")],
        "there must be exactly one claim file for `{subtask}`"
    );
    let holder = claims
        .holder(subtask)
        .expect("read the winning claim")
        .expect("the winner's claim must be on disk");
    assert_eq!(
        holder, *winner,
        "the file must hold the lease the winner was given"
    );
}

/// **Expiry is decided by the store's clock, and only a heartbeat moves it.**
///
/// Two claims are taken at the same store instant with the same lease length; one is heartbeated
/// before it expires and the other is left alone. Both stores are then swept *at the same instant*
/// and the outcomes differ — which is the assertion: nothing about the workers, the machine or the
/// wall clock decides expiry, only the store time the caller passes and whether a heartbeat landed.
///
/// The sweeps walk up to the exact millisecond of expiry (one before, then on) to show the boundary
/// is arithmetic rather than a matter of timing. This is the property a sleep could only ever
/// approximate: it is exercised at 1 ms resolution on a machine under any amount of load, without
/// the test waiting at all.
#[test]
fn expiry_follows_the_store_clock_and_the_heartbeat_moves_it() {
    let scratch = Scratch::new("store-clock");
    // Two independent stores, so one sweep instant can be passed to a heartbeated claim and to a
    // stalled one without the first sweep disturbing the second.
    let kept_store = scratch.claims("kept");
    let stalled_store = scratch.claims("stalled");

    // Both taken at store time 1 000 with the default lease, so both die at 91 000 unless renewed.
    let kept = kept_store
        .claim("kept", 1_000, DEFAULT_LEASE_MS)
        .expect("claim the one that will be heartbeated");
    let stalled = stalled_store
        .claim("stalled", 1_000, DEFAULT_LEASE_MS)
        .expect("claim the one that will be left alone");
    // Each expiry is the caller's number plus the lease, exactly: only possible because the module
    // never reads a clock of its own.
    assert_eq!(kept.expires_at_ms, 1_000 + DEFAULT_LEASE_MS);
    assert_eq!(stalled.expires_at_ms, 1_000 + DEFAULT_LEASE_MS);
    assert!(!kept.is_expired(1_000 + DEFAULT_LEASE_MS - 1));
    assert!(kept.is_expired(1_000 + DEFAULT_LEASE_MS));

    // The holder's heartbeat, on the store's clock, at its normal cadence.
    let renewed = kept_store
        .heartbeat(
            "kept",
            &kept.token,
            1_000 + DEFAULT_HEARTBEAT_MS,
            DEFAULT_LEASE_MS,
        )
        .expect("heartbeat");
    assert_eq!(
        renewed.expires_at_ms,
        1_000 + DEFAULT_HEARTBEAT_MS + DEFAULT_LEASE_MS,
        "a heartbeat extends the lease from the store's now, not from the old expiry"
    );
    assert_eq!(
        renewed.token, kept.token,
        "a heartbeat keeps the same holder"
    );
    assert_eq!(renewed.pid, kept.pid, "and the same pid");

    // ONE instant, two outcomes. 91 000 is the original expiry: the claim nobody heartbeated is
    // reclaimed here, and the heartbeated one survives it.
    let at_original_expiry = 1_000 + DEFAULT_LEASE_MS;
    assert!(
        kept_store
            .sweep(at_original_expiry)
            .expect("sweep the renewed store")
            .is_empty(),
        "a heartbeated lease must outlive its ORIGINAL expiry"
    );
    assert_eq!(
        stalled_store
            .sweep(at_original_expiry)
            .expect("sweep the stalled store"),
        vec!["stalled".to_string()],
        "a claim whose holder stopped heartbeating must be reclaimed once the store clock passes \
         the TTL"
    );
    assert!(
        kept_store.holder("kept").expect("read").is_some(),
        "the heartbeated claim is still held"
    );
    assert!(
        stalled_store.holder("stalled").expect("read").is_none(),
        "the swept claim file is gone"
    );

    // And the heartbeated lease dies on its OWN renewed instant: not one millisecond before.
    assert!(
        kept_store
            .sweep(renewed.expires_at_ms - 1)
            .expect("sweep before the renewed expiry")
            .is_empty(),
        "the renewed lease must survive the millisecond before its expiry"
    );
    assert_eq!(
        kept_store
            .sweep(renewed.expires_at_ms)
            .expect("sweep at the renewed expiry"),
        vec!["kept".to_string()],
        "at its renewed expiry the lease is reclaimed"
    );
    assert!(
        json_files(kept_store.dir()).is_empty() && json_files(stalled_store.dir()).is_empty(),
        "both stores must be empty after their sweeps"
    );

    // A claim taken at a wholly different store instant expires relative to THAT number, and a
    // smaller store time can never expire it — so no system-clock reading can be hiding in the
    // arithmetic.
    let elsewhere = scratch.claims("elsewhere");
    let far = elsewhere
        .claim("far", 5_000_000, DEFAULT_LEASE_MS)
        .expect("claim at another store instant");
    assert_eq!(far.expires_at_ms, 5_000_000 + DEFAULT_LEASE_MS);
    assert!(
        elsewhere
            .sweep(1_000)
            .expect("sweep at a small now")
            .is_empty(),
        "a small store time cannot expire a claim the store says is in the future"
    );
    assert_eq!(
        elsewhere
            .sweep(far.expires_at_ms)
            .expect("sweep at its expiry"),
        vec!["far".to_string()]
    );
}

/// **Retry classes stay per-subtask.** A transient failure returns its subtask to `Open`; a hard
/// failure moves its neighbour to `Exhausted`; neither touches the other.
///
/// The two halves of §5 live in different places and the test joins them the way a worker will: the
/// claim layer decides *who may run* a subtask (a released claim is a free slot), and the state
/// record folded into the graph decides *whether the planner hands it out again*. Asserting only
/// one of them would be the wrong evidence — a release with no state record would let a hard
/// failure be retried for ever, and a state record with no release would strand a transient one. So
/// the test checks the classified state, the claim slot and the neighbour, and requires the two
/// classes never to coincide.
#[test]
fn a_transient_failure_opens_one_subtask_and_a_hard_one_exhausts_its_neighbour() {
    let scratch = Scratch::new("retry-classes");
    let claims = scratch.claims("claims");

    let flaky = claims
        .claim("flaky", 1_000, DEFAULT_LEASE_MS)
        .expect("the subtask that will fail transiently");
    let broken = claims
        .claim("broken", 1_000, DEFAULT_LEASE_MS)
        .expect("the subtask that will fail hard");

    // The planner's record: both subtasks exist, and each failed claim lands its class on its own
    // id. `retry_state_for` is the one place that decides which state a class ends in.
    let mut graph = Graph::default();
    for id in ["flaky", "broken"] {
        graph
            .apply(&GraphEvent::Node {
                id: id.to_string(),
                kind: NodeKind::Subtask,
                ts: 1_000,
                fields: serde_json::Value::Null,
            })
            .expect("journal the subtask");
    }
    for (id, failure) in [("flaky", Failure::Transient), ("broken", Failure::Hard)] {
        graph
            .apply(&GraphEvent::State {
                id: id.to_string(),
                state: retry_state_for(&failure),
                ts: 1_100,
            })
            .expect("journal the state the failure class ends in");
    }

    // The classes land where they should, and they are not the same state.
    assert_eq!(graph.state("flaky"), Some(NodeState::Open));
    assert_eq!(graph.state("broken"), Some(NodeState::Exhausted));
    assert_ne!(
        graph.state("flaky"),
        graph.state("broken"),
        "the two retry classes must not collapse into one state"
    );

    // The transient failure releases the slot, and the slot really is open: a peer claim wins it.
    claims
        .release("flaky", &flaky.token)
        .expect("a transient failure releases the claim");
    assert_eq!(
        claims.holder("flaky").expect("read"),
        None,
        "a released subtask holds nobody, which is what `Open` means to the claim layer"
    );
    let retried = claims
        .claim("flaky", 2_000, DEFAULT_LEASE_MS)
        .expect("an `Open` subtask must be claimable again");
    assert!(claims.holds("flaky", &retried.token).expect("holds"));
    // The hard failure is NOT retried, so the planner never issues this claim again. The state,
    // not the absence of a file, is what stops it.
    assert_ne!(
        retry_state_for(&Failure::Hard),
        NodeState::Open,
        "an `Exhausted` subtask must not be handed out again"
    );

    // Neither class affected its neighbour, checked while both records exist.
    assert_eq!(
        claims.holder("broken").expect("read"),
        Some(broken.clone()),
        "the transient failure must not touch the hard-failing subtask's claim"
    );
    assert_eq!(
        graph.state("broken"),
        Some(NodeState::Exhausted),
        "…nor its recorded state"
    );
    assert_eq!(
        graph.state("flaky"),
        Some(NodeState::Open),
        "the hard failure must not resurrect the transient one's state"
    );
    assert_eq!(claims.holder("flaky").expect("read"), Some(retried.clone()));

    // Clearing the hard-failing slot changes the claim layer only: the state that keeps the planner
    // away from it is unchanged, and the retried subtask is still held.
    claims
        .release("broken", &broken.token)
        .expect("release the hard-failing claim");
    assert_eq!(claims.holder("broken").expect("read"), None);
    assert_eq!(
        graph.state("broken"),
        Some(NodeState::Exhausted),
        "releasing the claim is not a retry: the subtask stays exhausted"
    );
    assert_eq!(graph.state("flaky"), Some(NodeState::Open));
    assert!(claims.holds("flaky", &retried.token).expect("holds"));
}
