# Gate — a private memory never crosses a peer link (#71)

The requirement is "org knowledge shared, private memory private". Federation (#683) ships the
*asking*; `docs/spec/sage/federation.md` names the fences that keep a private record from crossing.
Nothing graded those fences, so they could be removed one at a time with every job still green.

```
run.sh --self-test   # prove every check goes RED when it should
run.sh               # check this worktree
```

## What it pins

```
fence_default   wire.rs  federation_scope_from keeps its `_ => None` catch-all (unset, `local` or an
                         unknown value is LOCAL) and does not also spell RecallScope::Local, so the
                         knob cannot be read as federated by accident and two spellings cannot drift
fence_no_peers  wire.rs  resolve_federation's `Ok(0)` arm sends FederationSend::default() AND states
                         the degrade reason: a node with no peer never posts a federated ask
fence_scope     wire.rs  the recall body still defaults the domain to "" (unscoped). Recall is
                         unscoped unless the caller names a domain, which is exactly gap G1
ownership       sage_node.rs  owns_url delegates to node_verdict().is_admitted(), keeps the https
                         arm and keeps the local node_is_jacks arm — so neither can be the only one
behaviour       wire.rs  the three tests that prove the fences end to end exist by name
                         (federation_off_sends_nothing_new…, federation_on_with_a_live_node…,
                         federation_on_with_the_listener_absent_degrades_to_local)
coherence       federation.md  still names G1 and G3, still states "a hub is a peer, never the
                         transport", and still cites sage-client.md and the guide agent #89
```

The fences are **behaviour**; #412 forbids building on the deck, so CI's `test` job runs the three
named tests and this gate pins the structure they need. It does not pretend a source scan is an
execution.

`coherence` is the half that stops the page drifting: G1 (an unscoped federated recall can return a
private row) and G3 (offboarding is forward-only) are open defects that make the topology a
proposal. Deleting the text is how an open gap becomes a silent one — unless someone then fixes
the code, which is the point at which this gate should be edited.

`--self-test` perturbs exactly what each check compares against, one thing at a time: the catch-all
arm, an explicit `Local` spelling, the `Ok(0)` arm, the degrade reason, the body's domain default,
the `is_admitted` delegation, the https arm, a renamed behavioural test, and each dropped gap or
rule. Each must go RED. A check only ever seen to pass is a claim, not a gate.
