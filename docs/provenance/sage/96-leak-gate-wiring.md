# Provenance — sage — #96 the leak gate was wired nowhere

**The observation.** #96 reported that test suites leak SAGE node scopes. Measured on
`origin/main` first, because the issue predates several fixes: a fresh tree on the Jetson, the
node-starting pair `rerank_wiring` + `rerank_gpu_wiring` under `--features live-transport`
through the one-at-a-time harness.
 
| | `sage-gui` | `jack-sage-node-*` scopes | `llama-server` |
|---|---|---|---|
| before the run | 2 | 0 | 2 |
| after the run | 2 | **0** | 2 |

`rc=0`, 14 passed + 10 passed, 0 failed, and the process had fully exited (`alive=0`) — so the
second row is a settled post-run state, not a sample taken mid-run. **The leak does not
reproduce**: zero new scopes across 24 node-starting tests.

**What was actually broken.** The protection exists and is wired in the *code* — `NodeScopeGuard`
is taken at 44 call sites, every Jack-started node covered, and the orphan watchdog is spawned on
the start path. What was missing is the half that cannot be re-remembered:

- `ops/sage-node-leak-gate.sh` was referenced by **no** CI step, hook or script. Its self-test
  passed 4/4, so it was sound and simply never ran — a guard a later refactor can delete with
  nothing to notice.
- `stub_sage_url()` and `no_scope_env()` in `tests/common/mod.rs` had **zero call sites** anywhere
  in the tree: a second, unwired answer to the question the guard already settles.

**Where the gate LIVES is load-bearing.** The first wiring put the step at `ops/…` and the public
gate went red with `No such file or directory` (public run 49039043395, feature-gates job). The
public workflow runs on the publish EXPORT, not the internal tree, and `ops/` is pruned by
`ops/publish-exclude.txt` — and so is `conformance/`, the other obvious home. Measured on a real
export rather than reasoned about: `ABSENT ops`, `ABSENT conformance`, `PRESENT scripts`; and after
the move, `ABSENT ops`, `ABSENT conformance`, **`PRESENT scripts/sage-node-leak-gate.sh`**. `scripts/`
is published and is already where `pr-gate.yml` invokes every other gate, so that is where it went.
The alternative — teaching the export to ship a `ops/` path — would drag the rest of `ops/` into
the public tree for one script.

**The fix.** The gate is now a required step (`gate_sage_node_leak`) in `pr-gate.yml`'s
`feature-gates` job, immediately after the live-transport leg on the same runner. The `fold` step
derives its list from `toJSON(steps)` and keys on the `gate_` prefix, so the new step is required
with no edit to the fold. The two dead helpers are deleted.

**Two properties the step is built around, both measured.**

*The negative control runs first and unconditionally*: `--self-test` exits 0 on 4 synthetic cases,
one of which is a real leak from an empty set. A comparison that silently stopped working would
otherwise report green forever.

*A patched runner has no user systemd manager*, so no scope can be created there and `--around`
answers **exit 3** — "stated, not failed", by the gate's own design. That is treated as a pass
rather than used to skip the tests, so the node path still runs and the gate starts biting for
free on any runner that does have a manager.

**Proofs in the PR, all on the Jetson with the branch files.** Self-test 4/4; the gate around a
clean run exits 0 with no new scope; a deliberately leaked node reds it; and a main-shaped run
does not false-red. Nothing here cites a reference tree.
