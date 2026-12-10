# Provenance — sage — #919 a turn that fails to verify keeps the facts it grounded

**The observation.** At an unverified turn end, `SageMemorySink::finish_turn` discarded the whole
staging buffer. The pre-fix branch is on `origin/main` at
`crates/jack-cli/src/sage.rs:2960` (`dropped: self.surface.drop_staged()`) with `committed: 0`, and
its comment says so in as many words: *"an aborted / errored / blocked turn drops everything
staged"*. Nothing was kept, so a fact the model had watched a check pass for — or read out of a file
it opened — died with the verdict, even though the check itself ran and its result did **not**
depend on the turn's goal proving out. The issue reports the volume: eight grounded findings lost in
one session.

**Where the loss is decided.** Two facts, separate:

1. `sage_remember` is turn-scoped and staged — `docs/spec/sage/sage-client.md` §3.2 records the
   model-facing text verbatim: *"It is committed at the end of this turn if the turn verifies, and
   dropped if it does not"*. The gate on the whole buffer is the spec's rule, not a bug.
2. The buffer had no per-record predicate, so "staged" was all-or-nothing. `RememberRequest` now
   carries `grounded: bool` (`crates/jack-sage/src/request.rs:138`), set at the ONE staging site
   (`sage.rs:1883`, `request.grounded = cited_grounding(input)`) and read at the turn end by
   `HttpSageTransport::commit_grounded_staged` (`wire.rs:4022`), which partitions the buffer,
   submits every grounded record through the same `commit_now` the verified path uses, counts the
   read-back's `committed`/`held` exactly as `commit_staged` does, and reports the ungrounded
   remainder as `ungrounded_dropped`.

**Grounded is read off the INPUT, not off the evidence arm.** `cited_grounding` tests the
`evidence`/`source` fields of the tool call and treats a blank or whitespace-only value as no
citation. Keying it to `evidence_body` instead would have made the marker dead in the default
configuration, because `JACK_SAGE_EVIDENCE` is default-OFF and `evidence_body` returns `None` when
it is — the keep would have been shipped switched off.

**The receipt had to change with it.** `TurnCommit::receipt` (`crates/jack-core/src/memory.rs:139`)
reached its `committed > 0` arm before its `!verified && dropped > 0` arm, so a turn that kept three
facts and dropped two would have reported the landed count and swallowed the loss; and the drop
arm's text claimed *"none of them cited…"* for a zero `committed`. The drop arm now precedes the
landing arm and names whichever halves are non-zero. A VERIFIED turn's wording is untouched.

**The kept half does not say "stored".** `memory-receipt` slices the `held` branch as everything
from `self.held > 0` to `self.committed > 0`, so the new arm sits INSIDE it and its wording is
graded as held-branch text. `stored {kept} grounded fact(s)` redded the gate: a held write must
never be read as stored. The mixed branch now says `kept {kept} grounded fact(s)`, and the comment
above the arm says "landed"/"nothing landed" rather than "stored"/"nothing was stored" — the comment
is in the same slice and a source scan does not honour `//`. The behavioural test pins `kept 3 …`.

**Removing the old call orphaned the surface method.** `finish_turn` was
`drop_staged`'s only caller, so replacing it with `commit_grounded_staged` left
`SageSurface::drop_staged` (`sage.rs:2282`) with no caller and `-D warnings` redded the
`jack-cli --features tui` leg on dead code. The method is deleted; the `SageTransport`
trait impl (`sage.rs:977`) stays because `commit_grounded_staged` still reaches the
transport tier, and a trait impl is not dead-code checked on its own.

**The new tests did not compile, then did not pass, and both were found by running them.**
Two defects the commit was pushed with, both now fixed. (1) `serve_write_node` takes
`submit: &str` (`wire.rs:6114`) while `accepted_submit()` returns `String`, so passing it
unborrowed was `E0308` at both call sites; every neighbouring test already spelled it
`&http_response(…)`, which is what the shape wanted. (2) With `stored: None` the fake
node's read-back holds nothing, so a grounded commit came back `Rejected { "the write was
NOT confirmed" }` — the committed write needs `Some(OBSERVED_STATUS_FILTER)`, the filter
the read-back queries with. Both are only visible by executing the served endpoint:
`cargo test -p jack-sage --lib <name>` in the `egress_tests` module, which the first
attempt at this missed by using `--exact` without the module path.

**Not observed.** Whether the node itself ever rejects a `grounded` submit differently from an
ungrounded one — the flag is Jack-side and is not sent on the wire. Also unmeasured: any recall
outcome for a kept-but-ungrounded sibling, and the real-world rate of grounded versus asserted
`remember_fact` calls in a session.

Fragments from one session on this issue; the pre-fix shape is the `origin/main` read above, not an
inference from the issue text.
