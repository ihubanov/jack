# #197 — the serialisation guard. STAGED proposal (operator wants it live AFTER auto-cancel has drained the queue).

**What it is:** one MWPS landed at a time; the next armed only when **main is green**; a red main
**freezes arming**. This is the merge-train behaviour CE does not provide, done with the pieces we have.

**Where it lives — `arm-mrs`.** That job already walks eligible MRs (`ops/arm-eligible-mrs.sh`) and arms
them; it already carries `interruptible: false` (it mutates other MRs). The guard is a precondition
added at the TOP of its selection:

1. **Read main's state.** Query the default branch's head pipeline. If it is **not `success`**, arm
   **nothing** this cycle and log one line naming the blocking commit + pipeline id.
2. **If main is green**, arm **the single oldest eligible MR** and stop — not all of them. The next
   cycle re-reads main after that MR lands.
3. **Prefer the MR with the most recent green pipeline** among candidates, so a stale-green branch is
   not chosen over a fresh one.

**What happens to an MR armed BEFORE main went red** — the case the operator named:
- **Its MWPS is REMOVED (unarmed), not left in place.** A red main freezes *landing*, not just arming;
  leaving MWPS armed would let the next green pipeline on that MR merge into a red tree — the exact
  four-in-a-row failure. `arm-mrs` must therefore *disarm* on red, then *re-arm* once main is green.
- The MR's own pipeline is **not re-run** (no runner cost) and the MR is **not closed or blocked on its
  own merit** — it **queues** until main is green, then is armed again oldest-first.
- An MR already merged when main goes red is unaffected; the freeze is on the *next* one.

**Why staged, not shipped with auto-cancel (#197 rec 1):** the operator — it "changes merge behaviour
for every open MR at once and I would rather not debug two CI changes against each other". Ship
auto-cancel, watch the queue drain, then land this.

**Cost:** ≈ 0 runner minutes — reuses main's pipeline state and the existing `arm-mrs` loop; the price
is *latency* (merges serialise), which is the point.

**Not yet implemented. AWAITING OPERATOR** for the go-ahead and the home (`arm-mrs` vs a dedicated job).
