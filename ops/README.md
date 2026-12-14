# ops — supervisor tooling (internal)

Not part of the Jack product; strip before any public release. Talks to herdr + the internal
GitLab to supervise the fleet.

    python3 ops/jack_ops.py status   # agents, registry, board, CI, commits
    python3 ops/jack_ops.py tick     # one line per ACTIONABLE event (for Monitor); silent otherwise
    python3 ops/jack_ops.py report   # evidence-graded report

**Grading rule:** progress counts only when an artifact proves it — a commit, an MR, a green
pipeline, a closed issue. An agent saying "done" is not evidence (local models announce-then-stop
and drop tool calls; see the plan's landmines).

**Two gotchas encoded here:** GitLab must be reached with `curl` (urllib gets Cloudflare 1010),
and a failed fetch returns `None` and is never treated as "empty" — otherwise the monitor would
flood false DOWN events.

## Measurement harnesses (not gates)

Named without "gate" on purpose: the gate-wiring meta-gate keys on `ops/*gate*` and correctly
demands CI naming or a manual-only declaration — which a multi-GB RSS sweep cannot satisfy.

    ops/dynmem-store-rss.sh --driver <release>/examples/open_store --mb 0,128,512
    ops/dynmem-store-rss.sh --self-test        # proves the smaps classifier can fire

| harness | issue | measures |
| --- | --- | --- |
| `dynmem-resident-budget.sh` | #277 | the shipped binary's per-run tool-result payload release |
| `child-bound-rss-soak.py` | #564 | a sub-agent's finalisation cost in RSS |
| `dynmem-store-rss.sh` | #574 | dynmem store RSS vs on-disk size, with the largest mapping named |
| `sage-node-cpu-sample.sh` | #72 | the live node's average cores over a window, read-only |

`dynmem-store-rss.sh` opens the store through the real API (`open_vector_store`), runs real queries,
then samples peak RSS (`VmHWM`) and settled RSS (`VmRSS`) plus the largest single mapping from
`/proc/<pid>/smaps`. It prints the allocator (`LD_PRELOAD`/`MALLOC_CONF`) with every row, because an
RSS number from a different allocator is not comparable with the prior table. Run it on the Jetson,
never a laptop: the 512 MB arm pushes several GB and the operator's sessions share this box.
