# Provenance — sage — #125 a held write is spooled and drained, never dropped

**The observation.** Every process of a user signs with the **same** signer key and the node allows
one in-flight transaction per signer, so concurrent sessions fence each other out. On `origin/main`
the SubmitClass::Held exhaustion arm at `crates/jack-sage/src/wire.rs` returned

```rust
return Err(SageError::Rejected {
    tool: tool.into(),
    detail: format!("signing key still held after {retries} held-retries"),
});
```

and the `sage_remember` caller treats a commit as best-effort, so the memory was gone: the error is
reported, nothing holds the write, and the loss rate grows with the session count. The issue's own
evidence is the volume lost in one session, not a single repro.

**The fences, read before choosing a fix.** Two classifications already existed and constrain what a
replay may do, so the fix is built on them rather than around them:

1. `SubmitClass::Indeterminate` is **never** resubmitted — the node may have signed, so a re-send
   could double-write; the node reconciles by `tx_hash`. The drain therefore only removes a record
   on `Ok`, and the spool never sees an indeterminate write it would then replay.
2. `SubmitClass::Held` is **safe** to resend, because the fence is checked before anything is signed
   or sent. That is the whole licence for the outbox.
3. `SubmitClass::AppV23Required` and a generic 503 return before the Held arm, so neither reaches
   the spool.

**The shape chosen: a local outbox, not a longer wait.** The brief allowed either "retry with
backoff bounded by time" or "a local outbox drained later". The outbox is what shipped, because a
jittered backoff long enough to outlast a busy fence holds the turn open, while a spool costs one
small file write and returns at once. `crates/jack-sage/src/outbox.rs` is the module: one
`<nanos>-<pid>-<n>.json` file per write, oldest-first by name, `{"tool":…,"body":…}`. The **body** is
stored, not the request — it is exactly what the wire carries, so a replay is byte-identical and no
outbox migration is needed if `submit_body` changes.

**Draining is at the START of the next write, one attempt each.** `submit_capturing` calls
`drain_outbox()` before it builds its own submit, so a drain can never deadlock against the lock the
write is about to take, and a turn never sleeps through a backlog: a record the fence still holds
stays spooled for the next drain. Straight to `submit_once`, not back through `submit_capturing`,
which would recurse into the drain. A non-zero count is memory that is safe but not yet stored,
which is why it is visible as the `HeldWriteOutbox` row in `jack vitals` rather than being silent.

**Activation and the debug default.** `JACK_SAGE_OUTBOX` wins; `--debug` otherwise selects
`<config-home>/debug/sage-outbox`, filled in `enable_write_audit` beside the audit path because that
is where the session's debug flag is known. `outbox_path: None` keeps the pre-#125 error exactly, so
an install without the knob has no new I/O.

**Three fixture literals, and the default home.** Adding a field to `HttpSageConfig` broke every
struct literal: the compile caught `crates/jack-sage/tests/wire.rs` and both `jack-cli` fixtures at
`sage.rs:6552`/`9078`. The first test then failed on my own wrong expectation — a blank override
falls through to `resolve_config_home`, whose default config home is `<home>/.jack`, so
`home.join("debug")` was `…/tester/debug/…` and the code was right. Two `spool` calls in a test also
needed `let _ =` because the function is `#[must_use]`.

**Not observed.** Whether the node accepts a replay of a body whose `tx_hash` already exists when
the original did commit-but-answered-held — the text lane is trusted here, not measured. Also
unmeasured: the real drain rate under production contention, and whether one record can be stranded
forever (nothing in this module expires a record; only the vitals count surfaces it).

Fragments from one session on this issue; the pre-fix arm is the `origin/main` read above, not an
inference from the issue text.
