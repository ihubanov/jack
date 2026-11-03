# Provenance — core — #448 the turn line and receipt carry the hold verdict

The verified-turn debug line (`jack-memory: verified=true committed=… held=… staged_dropped=…`)
and the model-visible receipt are produced in `jack-core` from `TurnCommit`. Before this change
they could only say a count, and the receipt hard-coded "the memory judge is unavailable" — false
once the judge answers and holds a write on its own score. Nothing was compiled or executed on the
lane's machine (#412); CI is the only executor.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-03 | **`TurnCommit` carries the node's verdict text.** A new `held_verdicts: Vec<String>` field (so `TurnCommit` is no longer `Copy`; the two log helpers borrow it) is populated by the CLI sink from the node's review-queue row. The debug line keeps its fixed prefix and appends ` held_verdicts=[…]` only when non-empty; the receipt says the facts are `HELD FOR REVIEW`, never "the judge is unavailable", and quotes the verdict when present. | This branch's `crates/jack-core/src/memory.rs` (`TurnCommit`, `receipt`) and `crates/jack-core/src/agent.rs` (`log_memory_commit`). Graded by `memory::tests::a_held_commit_reports_held_never_stored` (quotes `p=0.66`, rejects the "judge is unavailable" claim) and the existing stored/dropped receipts, which are unchanged. **Measured in CI only.** | `docs/spec/sage/sage-memory-gate.md` §4 | `crates/jack-core/src/memory.rs` (unit) |
