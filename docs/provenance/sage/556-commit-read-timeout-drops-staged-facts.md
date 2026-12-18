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
