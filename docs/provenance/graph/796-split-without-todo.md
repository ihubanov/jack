# #796: the split no longer depends on a `TodoWrite` call, and the onset gap is closed

## Observation

The #120 census on 0.2.5022 found 0 graph subtasks over 3h20m across three lanes. The planner was
not dormant: it spent an inference 13 of 13 times, every one `trigger=stagnation ready=0`.

`ready` counts ready **graph** nodes, and the split is gated on a *branching* frontier
(`pays_to_decompose` is false below two planned rows; `the_split_fires_iff_the_frontier_branches`
pins it). In a live turn the only writer of those nodes was `TodoWrite`, which mirrors each item
into the journal (`todo.rs` mints `todo-{hash:016x}-{occurrence}`; `register_with_journal` wires it
from `turn.rs` and `interactive.rs`). Every one of the 45 subtask ids in the census population was
`todo-<hash>-0`.

The onset was located to 0.2.4859 by build version: `TodoWrite` calls are 5–7 with 12 subtasks each
at 0.4850, then 0 calls and 0 subtasks from 4859 onward. 0.4859 resolves to commit `8bb66389`
(build PATCH is a `git rev-list --count` since tag `v0.2.0`); 0.4850 carries no commit on any ref,
bracketed to 2026-12-21 10:23–11:01 +0200.

**The three named surfaces did not change across that window.** `TodoWrite.txt` (21 lines both),
`prompt.rs`, `deferred.rs`, the `lib.rs` registration and `planner.rs` are byte-identical
(`acc6fca41544`, `f2c2cc936ecf`, `85ddca150ebc`, `65a11c1f727b`, `1575e4173393` on both sides). Nor
is the tool failing: 9 of 9 calls succeeded on 0.4984 and the only 0.5022 call succeeded, with no
refusal text anywhere. So the cause is not description, prompt, loading or the tool — it is that the
split was *reachable only through a tool the model stopped reaching for*, and the fix targets that
dependency directly.

The anchoring defect underneath: `Frontier::of` keys `ready_by_goal` on goal nodes, and only
`TodoWrite` ever anchored a `Goal`. A subtask hanging off nothing is counted by neither
`ready_total()` nor `stalled()`, and `spend_decomposition` declined a plan when no goal existed
because `Graph::apply` refuses a spawn edge with no `from` end. So `ready=0` was not a quiet
frontier, it was an anchorless one, and the arrival inference #877 bought was spent and dropped a
frame later.

## Red, then green

`split_without_todo` drives the planner with no `TodoWrite` call having happened and asserts the
gate reaches `Decision::Planner` and that the decomposition's rows land anchored — i.e. they appear
in `ready_total()`. At the pre-fix commit the inference fires and the plan is declined for want of a
goal (`ready=0`, zero anchored rows), matching the 5022 logs; with `goal_anchor` minting the record
the decomposition must hang off, the rows are counted and the split fires.

The paired arm keeps the old path honest: with a goal already present (the todo-bearing case), no
second goal is minted.

## Provenance note

Onset evidence is two captures, `jack-600228` (0.4850, `TodoWrite` at line 28164 followed two lines
later by `trigger=frontier_branch ready=3` and 12 subtasks) and `jack-1855139` (0.5022, five
consecutive `ready=0` inferences with the only `TodoWrite` at line 15721, after them). Both under
`~/.jack/debug/`.
