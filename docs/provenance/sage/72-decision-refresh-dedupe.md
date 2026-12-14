# #72 — the decisions tier re-bought its own answer

**The symptom.** The managed SAGE node burned **0.3355 cores continuously** (`cpu_s=100.75` over a
`window_s=300.29` sample of pid 3774312 from `/proc/<pid>/stat`, CLK_TCK-normalised). Its threads sat
in `futex_do_wait`/`ep_poll` rather than spinning, so it was not a hot loop but duty-cycled work.

**What drove it.** Every turn re-ran the same ~2.4 s embed+hybrid refresh for a cue whose answer it
already held. Sampled from three lane debug logs, `refresh records via hybrid in … ms` at intervals
of 15.7 s / 19.5 s / 29.9 s, each costing 2,202–2,607 ms: 1,535 refreshes in ~3 hours of lane life.
The tier was never cold — `tier now holds 5` on **1,568** of 1,635 refreshes and `6` on the other
66 — so the work was buying an answer the session already had.

**Why it repeated.** `recall_decisions` had only a `refreshing` flag answering "#is a refresh in
flight", never "#have we already answered this cue". `DecisionCache` held the items and that flag
and nothing else, so an unchanged cue still kicked a fresh wire call each turn.
`wait_for_decisions` makes it visible from the other side: it re-asks every 25 ms until the tier is
non-empty, and each re-ask with no refresh in flight bought another.

**The cure, and the rule it had to respect.** Recall must stay rapid, not rare — so the refresh was
made *cheaper per call*, not *less frequent*. `DecisionCache` gained `last_key`, the cue the slot
was filled for; a request whose cue matches is served from the slot without touching the wire, and a
cue that has MOVED still refreshes at once. `last_key` is set only AFTER the items (so a concurrent
reader cannot see a new key against an old list) and cleared on a failed refresh (so the next turn
retries rather than being told a stale list is the answer).

**Measured before the change:** `window_s=300.29 cpu_s=100.75000000000000000000 frac=.3355
cores=.335`.

**Re-measuring the same way.** The `done when` calls for the node's CPU to be re-read with the same method once #586 is in the managed node, so the sampling is no longer a one-off shell invocation: `ops/sage-node-cpu-sample.sh` reports AVERAGE CORES over a window from `/proc/<pid>/stat`, read-only. It resolves the pid once and re-resolves each sample, so a respawn is reported rather than averaged across two processes, and its parse anchors on the last `)` because `comm` may carry spaces. It samples whatever managed node is live, so it is run on the Jetson against real traffic, not a laptop.
