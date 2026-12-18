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
