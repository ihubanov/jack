# Gate — turn-end memory receipt (#494)

One turn-end pass reported `committed=2 held=0` and told the model "memory: stored 2 fact(s)",
while `sage-write-audit.jsonl` recorded `readback.confirmation:"held"`, `new_held:true`,
`ran:true` for both writes. The node was holding both records `proposed`, pending review. The
receipt counted a **submit-accepted** write as durable and ignored the read-back #487 added.

```
run.sh --self-test   # prove every check goes RED when it should
run.sh               # check this worktree
```

## What it pins

```
counts     wire.rs  commit_staged returns StagedCommit; Confirmation::Held => counts.held += 1
           sage.rs  the sink forwards counts.held / counts.committed, and never derives
                    `held` from held_verdicts.len() (a bounded, content-matched queue read)
receipt    memory.rs  TurnCommit::receipt tests held > 0 BEFORE committed > 0, and the held
                      branch says "pending consensus at read-back" (a time-scoped
                      observation), uses no review-queue vocabulary, and never says "stored"
evidence   sage.rs  the behavioural test a_readback_hold_is_held_even_when_the_review_queue_is_silent
                     exists, so the behaviour is proven by `cargo test` and not by a scan alone
surface    agent.rs  the turn-end line spells held=, so held=N committed=0 is observable at all
fixture    fixtures/held-turn.json  the two measured audit rows must land on the held branch
```

The counts mapping is **behaviour**; #412 forbids building on the deck, so the behavioural half is
proven by CI's `test` job (which runs the named test). This gate pins the structure that behaviour
needs and requires the test to exist — it does not pretend a source scan is an execution.

`--self-test` perturbs exactly what each check compares against, one thing at a time: the pre-fix
sink, a `Held` read-back counted as committed, a held branch whose sentence says "stored", a held
branch that drifts back to "held for review" (#488), held and committed branches swapping order,
the debug line losing `held=`, and a fixture with no held row. Each must go RED. A check only ever
seen to pass is a claim, not a gate.
