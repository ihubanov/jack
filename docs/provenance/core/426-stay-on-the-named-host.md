# Provenance — core — #426: the lane stays on the host the task names

**Jack's own design; no reference behavior was observed.** Issue #426 reports a lane that, asked why
two stand-ins survived a census, read `~/.ssh/config`, found a host alias and ran read-only commands
over SSH on the persistent macOS runner — including a temporary script `/tmp/probe366.sh` there.
Nothing in its brief named that host. The result happened to be correct (both pids predate the run,
so they are leftovers, not this run's), which is the reason the scope rule has to be written down:
the failure was not a wrong answer, it was an unreviewed reach onto a machine the task did not name,
and read-only is the shape it will take next time too.

The operating discipline (`SPEC_OPERATING_DISCIPLINE`, `crates/jack-core/src/prompt.rs`) gains one
bullet, in the same voice as its neighbours: stay on the machine and the systems the task names; a
new host is a question for the operator before it is an action.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-31 | **The operating discipline keeps the lane on the host the task names (#426).** The overlay says to work on the host and systems the brief names, that another host is a new place with its own blast radius, and that reaching one — a second machine, a remote runner, a box found in a config file — is a question for the operator before it is an action. The `Read-only is still a visit` clause is part of the bullet, because the reported reach was read-only: an agent that treats read-only as exempt repeats the same reach. Existing rules are unchanged, and the bullet is `Static` (always on, above the cache boundary) like the rest of the overlay. | Implemented in `crates/jack-core/src/prompt.rs` (`SPEC_OPERATING_DISCIPLINE`); graded by `prompt::tests::the_operating_discipline_stays_on_the_host_the_task_names`, which asserts the phrases on the ASSEMBLED prompt so a constant no live turn sends cannot satisfy it. The #426 scope note (the SSH reach into a host the brief never named) is the observation. | `docs/AGENTIC_HARNESS_SPEC.md` §2 (the operating-discipline overlay) | — (unit fixture; no reference behavior reproduced) |

**Non-coverage:** does not prove the model now stays on its named host on live work — that needs a
lane measurement after a future task where a tempting second host exists, which this change cannot
run here. The bullet also does not restrict a host the brief *does* name, and adds no permission,
tool or sandbox enforcement: it is prompt guidance, and the gate that actually stops a reach is the
sandbox/egress layer, unchanged here.
