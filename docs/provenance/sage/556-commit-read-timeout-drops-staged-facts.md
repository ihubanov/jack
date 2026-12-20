# Provenance — sage — #556 ONE read timeout on the turn-end commit drops the turn's staged facts

**The observation, reproduced on the Jetson at the branch tree.** `crates/jack-cli/src/sage.rs`,
test `sage::tests::a_commit_read_timeout_must_not_drop_the_turns_staged_facts` drives the REAL
commit path — `MemoryCapture::finish_turn` → `SageMemorySink::finish_turn_with_gate` →
`SageSurface::commit_staged` → the HTTP submit — against a mock node that accepts the connection,
reads the commit request, and then answers nothing for 90 s. Command run (Jetson AGX Orin, cargo
target `target-jack`, `--features live-transport`):

```
cargo test -p jack-cli --features live-transport --bin jack -- --exact --nocapture \
  sage::tests::a_commit_read_timeout_must_not_drop_the_turns_staged_facts
```

`test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1055 filtered out; finished in 71.06s`
(exit 101).

**What the mock node received.** The connection was ACCEPTED and the whole commit body read, so
the node was up; only its answer was late:

```
WITNESS #556 slow_connection_received=["/v1/memory/submit {\"confidence_score\":0.8,\"content\":\"the fact staged on the turn whose commit timed out\",\"domain_tag\":\"jack.agents.facts\",\"embedding\":null,\"memory_type\":\"fact\",\"provider\":\"test\"}"]
```

**The receipt the code produced** (`commit_elapsed=61.049481775s`, i.e. the 60 s write deadline of
`http::request` in `crates/jack-sage/src/http.rs:110`):

```
memory: the facts staged this turn were NOT stored — the commit failed (SAGE transport error: SAGE node unreachable at http://127.0.0.1:39801: read response: read timeout with no header terminator yet (the peer is still loading?)). Nothing from this turn is in the node; re-state anything that must persist.
```

That is the operator's receipt verbatim apart from the port — including the wording
`SAGE node unreachable at …: read response: read timeout with no header terminator yet (the peer
is still loading?)`, which comes from `wire.rs::submit_once`'s `SageError::Transport` wrapper over
the empty-buffer timeout message in `http.rs::read_response`.

**Proof the records were dropped.** After the failed commit:

- `staged_after_failure=[]` — `commit_staged` takes (`take_staged`) the buffer BEFORE submitting
  (`crates/jack-sage/src/wire.rs:4102`), so the transport failure leaves it empty;
- `spooled_on_disk=0` with `outbox_path` pointed at a scratch dir — #125's durable spool is only
  written for the signing-fence `Held` class (`wire.rs::submit_capturing`), never for a transport
  error, so nothing on disk holds the record;
- `submits_seen=[]` after a second `finish_turn(true, …)` — the next turn sends no submit at all.

**Behaviour claims.** The 60 s write deadline is `http::request` (`http.rs:110`,
`request_timeout(… Duration::from_secs(60))`); only recall (§451) and the review/rerank surface
have their own shorter deadlines. A transport error is classified unreachable by
`SageError::is_transport()` and short-circuits the rest of the drained buffer. No seam was added
for this proof: the test waits the production 60 s deadline, and the only existing seam used is
`HttpSageConfig::outbox_path` (#125), set to a scratch dir.

## The fix, and the same test observed GREEN on the Jetson

`test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1103 filtered out; finished in 60.37s`
(exit 0), same command, same 60 s production deadline.

```
sage-submit: node slow, commit QUEUED at …/jack-cli-556-outbox-…/01797600147598056441-…json (will retry until the node accepts it)
WITNESS #556 commit_elapsed=60.261574713s
WITNESS #556 failure=None
WITNESS #556 receipt=memory: 1 fact(s) are QUEUED — the SAGE node was slow to answer (alive, but it
  missed the commit deadline). They are kept on this machine and retried with backoff until the node
  accepts them, at this turn and after a restart. Nothing from this turn is lost and no further
  write is needed.
WITNESS #556 staged_after_failure=[]
WITNESS #556 spooled_on_disk=1
WITNESS #556 submits_seen=["the fact staged on the turn whose commit timed out"]
```

- `failure=None`: a read timeout is no longer reported as a failed commit.
- `spooled_on_disk=1`: the record is in the durable outbox (the scratch `outbox_path`), written by
  the new queue-on-timeout path.
- `submits_seen=[…]`: the retrier delivered it on a later attempt — the mock answers normally after
  the one slow connection — so the fact reached the node despite the deadline.
- The receipt is the queued arm: no `NOT stored`, no `re-state`.

**What made it slow vs gone.** `wire::transport_error` (new) words a deadline failure
`SAGE node slow at …` and a refused/unresolvable connection `SAGE node unreachable at …`;
`SageError::is_slow_timeout()` → `http::is_timeout` (which rejects `connection refused` and
`no such host` before looking for a timeout word) decides the queue path. Only a **slow** timeout
queues; a refused connection still reports unreachable.

**The outbox retry.** `HttpSageTransport::spawn_outbox_retry` starts one retrier per process
(`retrying` `AtomicBool` latch, shared by every clone); its loop drains the outbox with doubling
backoff (`OUTBOX_RETRY_FIRST_MS` 1 s → `OUTBOX_RETRY_MAX_MS` 30 s cap) and **no attempt ceiling**,
returning when the queue is empty. `drain_outbox` takes `drain_lock` (a `try_lock`) so the retrier
and the per-write drain never submit one record twice. `spawn_startup_drain` hands a non-empty
queue to the retrier after its first pass, so a queued record survives a restart.
`crate::outbox::outbox()` is now resolved unconditionally (it was `--debug`-only), so a session
without `--debug` has somewhere to keep the write.

**Touched tests, all green on the same Jetson run** (cargo, jetson-agx-orin):
`jack-core` `memory_capture`/`done_check_906`/`harness_fact_488`/`stop_gate` — 9 + 1 + 10 + 21
passed; `jack-sage --lib -- outbox::tests:: http::tests::` — 15 passed.

## Security review #561 — HIGH + MEDIUM + LOW fixes, with a test for each

**The HIGH (durability).** `outbox.rs` wrote the record with a bare `file.write_all(&text)` —
no `sync_all`, no atomic publish, no directory fsync — so `spool_unconfirmed` returned a path
whose bytes were only in the page cache, and a failed write left a partial `<nanos>-<pid>-<n>.json`
that the next drain could not parse. The record is now written to a `.<name>.tmp.<pid>.<seq>`
sibling in the same directory, `sync_all`-ed, hard-linked into its final `.json` name (so the name
only exists once the bytes are on the device), and the directory fsync-ed; a failed write or a
failed publish removes the temp file and returns the error. The temp name carries no `.json`
extension, so `spool_files` can never queue it.

RED-proof tests (`crates/jack-sage/src/outbox.rs`, cargo, jetson-agx-orin):
`a_record_is_synced_before_it_is_published_and_a_failure_leaves_nothing_behind` asserts the sync
runs BEFORE the final name is linked, and that a failed sync and a failed link each leave NO
`.json` and NO temp sibling; `spool_unconfirmed_publishes_one_complete_record_and_no_temp` asserts
the returned path is the only file in the directory and parses.
`test result: ok. 21 passed; 0 failed; 0 ignored; 0 measured; 347 filtered out` (`cargo test -p jack-sage --lib outbox`).

**The MEDIUMs / LOWs, each with a test.**
- Read-back scoping (`wire.rs`): the content-only probe is now bounded by the spool's own write
  time and is scoped to the spooled body's `domain_tag` and the signer's agent id, so another
  lane's or domain's same-text record cannot retire this queued write, and a node that omits
  `created_at` no longer lets a stale record retire it.
  Re-runs: `wire::outbox_b2_b3_tests::an_older_record_does_not_retire_the_spool`,
  `a_same_text_record_in_another_domain_or_from_another_agent_is_not_this_write`,
  `the_spooled_domain_is_read_off_the_body_for_the_scoped_probe` — all ok.
- Embedder outage / unclassifiable record (`wire.rs`): a record the read-back cannot classify
  (accepted-but-unverified) is counted and at `OUTBOX_UNCLASSIFIED_MAX` dead-lettered with a
  notice instead of `continue`-ing forever with no ceiling.
  `an_unclassifiable_record_is_counted_and_eventually_dead_lettered` — ok (notice printed:
  `… moved to dead-letter — the outbox could not classify this write after 16 drains …`).
- Poisoned drain lock + retry latch (`wire.rs`): `drain_lock.try_lock()` now recovers
  `TryLockError::Poisoned` with `into_inner` (as every other lock in the file does), and the
  `retrying` `AtomicBool` is released by a `RetryLatchGuard` drop guard, so a panic cannot disable
  outbox draining for the rest of the process.
  `a_poisoned_drain_lock_still_drains_the_outbox`, `the_retry_latch_is_released_when_the_retrier_panics` — ok.
- Queue privacy (`outbox.rs`): the queue directory is created `0o700` and every record, dead-letter
  file and dead-letter note is `0o600` regardless of umask.
  `the_queue_and_its_records_are_private_to_the_owner` — ok.
- Cross-session replay (`outbox.rs`/`wire.rs`): `Spooled` now records the writing signer's agent
  id, and the drain leaves a foreign record on disk for the session that owns the signer instead
  of resubmitting session A's fact under session B's signer.
  `a_record_from_another_signers_agent_is_not_submitted` — ok.
- `dead-letter/` visibility (`vitals.rs`): a new `outbox-dead-letter` row counts the directory;
  the registry test's `CHECK_IDS` was updated (29 ids).
  `cargo test -p jack-cli --test vitals` → `test result: ok. 34 passed; 0 failed; 0 ignored; 0 measured`.
- Causal order / head-blocking (`wire.rs`): a failing record below `OUTBOX_DEFER_AFTER` holds the
  queue in order; a head that reached the threshold is DEFERRED (skipped without consuming the
  pass budget) so the per-write drain capped at 1 reaches the record behind it.
  `a_failing_record_holds_the_queue_in_order_below_the_deferral_threshold`,
  `a_perpetually_held_head_is_deferred_so_the_record_behind_it_is_reached` — ok.
- Legacy queue migration (finding 6, `outbox.rs`): a queue an old build spooled under the
  `--debug` path is moved into the live queue, without clobbering a record already present.
  `a_legacy_debug_queue_is_migrated_into_the_live_queue` — ok.
- `delivered()` no longer discards the removal error; the attempt sidecar is cleared only on
  success. `delivered_reports_a_record_it_could_not_remove` — ok.

**Regression guards kept green.** The 409-fence class stays spooled (`is_definite_refusal`,
`wire.rs:1857-1865`) and a generic non-fence 409 is still `Fail`/dead-lettered:
`cargo test -p jack-sage --test outbox_retry_no_double_write` →
`test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.11s`.
Full lib: `cargo test -p jack-sage --lib` →
`test result: ok. 368 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 8.90s`.
Clippy: `cargo clippy -p jack-sage --all-targets -- -D warnings` → `Finished dev profile`.
Format: `rustfmt --edition 2021 --check` on the four touched files → `FMT_RC=0`.

## The test's 90 s wall-clock wait (#644 CI observed 90.36 s against a 90 s deadline)

**The observation.** On #644's CI run, `sage::tests::a_commit_read_timeout_must_not_drop_the_turns_staged_facts`
took `90.36 s` against a `90 s` CI deadline, so the test was flaky on TIME alone — the assertion
never changed. Two wall-clock constants in the test itself were the whole cost: the mock node's slow
connection slept `90 s` (`std::thread::sleep(Duration::from_secs(90))`, `sage.rs:7394` before this
change) and the delivery wait polled `submits` until a `90 s` deadline (`sage.rs:7513`). Both hung
off the production 60 s write deadline in `http::request` (`http.rs:110`, hard-coded
`Duration::from_secs(60)`), so proving the slow-node path cost two full production timeouts in a
single test.

**What made it deterministic — no wall-clock seconds and no polling.**

- `HttpSageConfig::commit_timeout` (new seam, `wire.rs` beside `recall_timeout`, default
  `http::DEFAULT_REQUEST_TIMEOUT` = 60 s from `http.rs`). `submit_once` now calls
  `http::request_timeout(url, "POST", &headers, body, self.config.commit_timeout)` instead of
  `http::request(...)`; the production value is unchanged (60 s).
- The test sets `config.commit_timeout = Duration::from_secs(1)`, so the slow connection costs about
  one second instead of sixty.
- The mock's slow connection now **holds the answer until the client drops it** — a blocking
  `sock.read(&mut byte)` that returns 0 when the client closes on its deadline — instead of sleeping
  90 s. The node never sets the clock; the client's own deadline ends the connection.
- Delivery is **event-driven**: the node sends on an `mpsc::channel` the moment it accepts the
  staged fact, and the test waits `delivered_rx.recv_timeout(20 s)`. The 20 s ceiling is only the
  failure path; a working run returns the instant the retrier delivers (~2 s: one 1 s write deadline
  plus one 1 s backoff pause).

**Verified on the Jetson** (cargo, `target-556`, `--features live-transport`): the test passes in
seconds, not 90. (See the run log recorded in the MR.)

