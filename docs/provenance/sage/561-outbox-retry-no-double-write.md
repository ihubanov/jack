# Provenance — sage — #561 a timed-out submit may already have committed (outbox rework)

**The observation.** #556's check on a slow node produced `WITNESS #556 spooled_on_disk=1` and
`WITNESS #556 submits_seen=["the fact staged on the turn whose commit timed out"]` — the record
queued after a read timeout and was re-submitted on a later drain
(`docs/provenance/sage/556-commit-read-timeout-drops-staged-facts.md`). A non-task memory submit
carries **no idempotency key** (`crates/jack-sage/src/submit_class.rs`, test
`a_fact_submit_carries_no_idempotency_key`), so that re-submission is a second copy whenever the
node had in fact committed the first attempt before its answer was lost.

**What the code did before this change.** `drain_outbox` posted the spooled body blind, and a
permanent refusal (`SubmitClass::Fail` / `GrantMissing`) left the record in the queue forever while
`outbox::count` counted every `.json` entry — including a file `pending` could not parse — so a
stray file kept the retrier looping on an empty list. `drain_outbox`'s lock was a per-process
`Mutex`, which the fleet's other Jack processes cannot see. `TurnCommit::receipt` returned the
`queued` arm **first**, so a mixed turn reported only "N fact(s) are QUEUED … Nothing from this
turn is lost", and a failure with records already queued told the model to re-state them.

**The five findings and where each is fixed.**

1. `wire.rs::drain_outbox` reads a spooled record back **by content** (`write_readback` +
   `Confirmation`) before resubmitting: `Committed` / `Held` / `Superseded` retires the spooled
   copy, `Missing` submits, anything unmeasured keeps it. `spooled_content` extracts the content.
   Test: `crates/jack-sage/tests/outbox_retry_no_double_write.rs`
   (`a_spooled_retry_must_read_back_by_content_instead_of_posting_a_second_copy`, plus the
   `…still_submits_when_the_read_back_finds_nothing` control).
2. `wire.rs::queue_slow_write` keeps the replacement and evidence intent: a replacement target is
   **refused** rather than queued (a submit body carries no replacement field, so a replay would be
   a plain INSERT that never supersedes the old record); when `config.evidence` is on the upload
   runs at queue time and the spooled body carries the returned `evidence_id`. Tests:
   `a_queued_replacement_is_refused_rather_than_replayed_as_a_plain_insert`,
   `a_queued_write_uploads_its_evidence_and_spools_the_id`.
3. `outbox.rs` gains `parse_spooled` / `spool_files` / `unparsable` / `dead_letter`; `count` is
   `pending(..).len()` so it only counts deliverable records. `drain_outbox` quarantines an
   unparsable file and dead-letters a permanent refusal (`Fail` / `GrantMissing`) with a notice.
   Test: `outbox::tests::an_unparsable_file_is_quarantined_and_never_counted_as_queued`.
4. `memory.rs::TurnCommit::receipt` — the `queued` arm is additive (names committed / held /
   unverified / dropped), only says "Nothing from this turn is lost" when nothing was dropped, and
   a failure with records queued no longer says "NOT stored" or asks for a re-state. Test:
   `a_queued_receipt_names_every_other_count_and_never_hides_a_loss`.
5. `outbox.rs::DrainLock` — `flock(LOCK_EX | LOCK_NB)` on `<dir>/.drain.lock` (Linux; process-local
   guard elsewhere, matching `jack-core`'s `TeamFileLock`), taken non-blocking in `drain_outbox`.
   Test: `outbox::tests::the_drain_lock_excludes_a_second_acquirer`.

**Conservative choices, noted rather than researched.** `Held` stays spooled for the next drain
(one attempt per record, no sleep on the turn path). A queued replacement is refused rather than
made replayable — the four-call supersession protocol needs the old id, which a submit body does
not carry. An evidence upload that fails at queue time leaves the record unqueued rather than
queued without the evidence link.

**CI RED at `237396c28` — two tests, and which side was wrong (proven by a Jetson run).**
`pr-gate` run `50323818290` failed with exactly two tests:

* `memory::tests::a_queued_receipt_names_every_other_count_and_never_hides_a_loss` panicked at
  `crates/jack-core/src/memory.rs:1558` with the receipt
  `memory: the commit failed part-way (connection reset). 2 fact(s) are QUEUED in the durable
  outbox and WILL be retried until the node accepts them — do NOT re-state those.` The assertion
  was `!receipt.contains("re-state")`, which cannot tell a **prohibition** ("do NOT re-state") from
  an **instruction** ("re-state anything that must persist"). Finding 4 asks for the prohibition,
  so the **assertion was wrong**: it now asserts `!contains("re-state anything")` and
  `contains("do NOT re-state")`.
* `sage::tests::a_commit_read_timeout_must_not_drop_the_turns_staged_facts` panicked at
  `crates/jack-cli/src/sage.rs:7402` (`delivered == false`). The Jetson witness showed the spool
  WAS written and the retrier DID drain it:
  `WITNESS #556 spooled_on_disk=2`,
  `sage-submit: node slow, commit QUEUED at …json (will retry until the node accepts it)`,
  then `sage-submit: spooled record at … is ALREADY in the store (an earlier submit timed out
  after committing); retired without resubmitting` and `WITNESS #556 submits_seen=[]`. The
  finding-1 read-back-before-resubmit behaved as designed; the **mock node was wrong** — it
  answered the observed-lane query with the fact record before it had accepted any submit (the
  slow connection only slept, never committed), so it claimed to hold a record it never took. The
  mock now reports the fact only once `submits` actually contains it.

No reference source tree was consulted; the only inputs are `docs/spec/`, `conformance/fixtures/`
and this crate's own tests.

**CI RED at `40acf8535` — three EXISTING `wire::egress_tests` (proven on a Jetson run).**
`cargo test -p jack-sage --lib -- wire::egress_tests` failed
`a_write_the_fence_never_releases_is_spooled_and_drained_by_the_next_write`,
`the_startup_drain_delivers_what_an_earlier_session_left`, and
`the_exit_drain_delivers_synchronously` (`count == 0` assertion, left: 1). The cause: the
finding-1 content read-back ran for EVERY spooled record, including the #125 fence-held spool,
where a resubmit is provably safe (the fence is checked before anything is signed or sent). The
read-back's embed+query round trips consumed the scripted responses the egress tests drive, so
the record was never resubmitted. **The code was wrong, not the tests.**

The fix marks the spool **intent**: `outbox::spool` (the pre-existing #125 entry point) writes
`"intent":"held"`; `outbox::spool_unconfirmed` (the #556 slow-node queue) writes
`"intent":"unconfirmed"`; `drain_outbox` reads the record back by content only when the intent is
`Unconfirmed`. A record with **no marker** (written by #556 before the marker existed) or an
unrecognised one reads back as `Unconfirmed` — the only default that cannot create a duplicate.
`queue_slow_write` now spools with `spool_unconfirmed`. Tests: `outbox::tests::
the_spool_intent_round_trips_and_an_unmarked_record_is_unconfirmed`, plus the existing three
egress tests passing UNCHANGED on the Jetson:
`test result: ok. 107 passed; 0 failed` (egress suite), `352 passed; 0 failed` (`jack-sage --lib`),
`2 passed; 0 failed` (`outbox_retry_no_double_write`), `99 passed; 0 failed` (`jack-cli sage::tests`),
`1970 passed; 0 failed` (`jack-core --lib`).

**Security's 2026-12-18T17:47Z re-review — findings B2 and B3.** Two defects remained in the
finding-1 and finding-3 work above.

* **B2 — the content probe was content-only.** `write_readback` matched on
  `record.content.trim() == request.content.trim()` with no time bound, so a store already holding
  the same text from an earlier turn (a re-stated fact, or the same text in another domain) let a
  spooled `Unconfirmed` record retire as committed without ever being submitted. Fix: the wire
  record carries `created_at` (`WireMemoryRecord.created_at`), and `write_readback_since` now
  matches a same-content record ONLY when `record_since(&record.created_at, after_epoch_s)` holds
  — `created_at >= spool_time - OUTBOX_READBACK_SKEW_SECONDS` (300 s: the 60 s read deadline plus
  clock skew), read from the spool filename's leading unix-nanos field by the new
  `outbox::spooled_at_seconds` (mtime fallback; `None` only when neither yields a time). An older
  record, or one with an absent/unparseable `created_at`, is ABSENT → submit.
* **B3 — the dead-letter set was too wide.** `drain_outbox` dead-lettered every
  `SubmitClass::Fail | GrantMissing`, but `Fail` is every non-2xx that is not 202 / the fence /
  403 `missing_write_grant` — a plain 502, a fence-less 503, a 504, a 429, a 408. A restarting or
  throttling node killed the record permanently instead of retrying. Fix: the new
  `is_definite_refusal(status, class)` dead-letters only a non-fence 4xx other than 408 and 429,
  plus `GrantMissing`; 5xx and 429/408 stay spooled for the backoff. `classify_submit` is
  unchanged — the predicate over `(status, class)` was the smallest change.

Tests (RED at the unmodified head, GREEN after the fix, both proven on the Jetson):
`a_spooled_retry_must_not_retire_against_an_older_identical_record` (+ the hit-side control
`…still_retires_against_a_record_created_at_the_spool_time`),
`a_transient_5xx_or_throttle_must_keep_the_record_spooled`, and
`a_definite_4xx_refusal_is_dead_lettered` in
`crates/jack-sage/tests/outbox_retry_no_double_write.rs`; unit-level
`only_a_definite_refusal_dead_letters`, `an_older_record_does_not_retire_the_spool` and
`the_rfc3339_parser_reads_offsets_and_fractional_seconds` in
`crates/jack-sage/src/wire.rs::outbox_b2_b3_tests`. Negative control: reverting the B3 predicate or
the B2 time bound in the copied Jetson tree turns the matching test red on its exact assertion.

**B3 regression (security's re-review at `ae4cde825`), fixed in the follow-up head.** The first B3
predicate keyed on the raw status: `(400..500).contains(&status) && status != 408 && status != 429`.
That dead-lettered a **`Held` fence arriving as a 409** — `classify_submit` returns `Held` for 503
*or* 409 when the body names the fence (`submit_class.rs` records the fenced body observed through
a 409-producing transport) — although the drain's own comment says a `Held` fence stays spooled and
is safe to resend (the fence is checked before anything is signed or sent). `AppV23Required` has the
same shape: it is a 409 about the node's version, not a refusal of the body, and it now must not
ride the 4xx arm either. Fix: `is_definite_refusal` checks the **class** before the status —
`matches!(class, SubmitClass::Held | SubmitClass::AppV23Required) => false`. `GrantMissing` stays a
definite refusal; a non-fence `Fail` 4xx other than 408/429 stays one; 5xx/429/408 stay spooled.
Graded by `outbox_b2_b3_tests::only_a_definite_refusal_dead_letters` (409 and 503 under both
`Held` and `AppV23Required` → false) and
`a_held_fence_at_409_must_keep_the_record_spooled` in
`crates/jack-sage/tests/outbox_retry_no_double_write.rs` (a mock node answering 409 and 503 with a
fence body leaves the record spooled and dead-letters nothing).
