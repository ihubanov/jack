# Provenance — tools — cross-process locks held by a description, not by the file's existence (#303)

**Observed by running the shell interleaving from the issue, then by construction.** The defect is a
two-step sequence — judge a lock stale from its mtime, then `remove_file` as a separate operation —
so the second step acts on a filesystem state in which a lock taken moments ago can be the one that
goes. Both live locks had the shape verbatim.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **A lock judged stale and unlinked in two steps loses a freshly taken lock.** A shell reproduction with no lock code at all: age a lock two minutes, break-and-take it, then have the first waiter act on its old judgement — the survivor's lock is gone and the next `create_new` succeeds beside a live holder. `metadata().modified()` and `remove_file` read different states, and nothing re-checks between them. | Reproduced outside the product, so the fault is in the SHAPE and not in either lock's own logic: `: > $L; touch -d '2 minutes ago' $L` (A waits on an aged lock), `rm -f $L; touch $L` (B breaks it and takes a fresh one), `rm -f $L` (A acts on its judgement), `[ -e $L ] || echo "A unlinked B's fresh lock"`. Prints the message. | — (no reference page) | — (the shell transcript is its own fixture) |
| 2026-12-15 | **`flock(2)` held on an open file description removes the judgement entirely.** The lock becomes the description rather than the file's existence or its age, so there is nothing to compare and nothing to unlink: the second `LOCK_EX` is refused while the first description lives, and the kernel releases it on death. Staleness was only ever a proxy for "the holder is gone", which the kernel already knows. | Both former call sites now go through one `jack_tools::advisory_lock::try_lock`; the store's stale `metadata`/`remove_file` pair and `sage_node`'s inline copy of it are deleted, along with the now-uncompared `STALE_LOCK` and `LOCK_STALE` constants. | — | — |
| 2026-12-15 | **The lock file is deliberately NOT unlinked on release.** Unlinking a `flock`ed name is what reintroduces a race — a third process can hold a description on a name a later `create` brings back as a different inode, and then two descriptions exist for what looks like one lock. The file persists as an inert sidecar and only its flock carries meaning. | `release_leaves_the_name_in_place` and `a_released_lock_leaves_its_sidecar_and_can_be_retaken` assert the name still exists after release and that the released lock is plain re-takeable. | — | — |
| 2026-12-15 | **A back-dated lock under a live holder is not stale.** Back-dating is exactly what the old age rule keyed on, so it is the case that fails if the rule is ever reinstated: the store's test back-dates 600 s (past the old 30 s and 120 s windows), asserts the second taker still reports busy, then asserts release frees it at once with no window to sit out. | `a_backdated_lock_under_a_live_holder_is_not_stale` in `schedule_store` and `an_old_lock_under_a_live_holder_is_still_busy` in `advisory_lock`. | — | — |
| 2026-12-15 | **A killed holder's lock is released at once by the kernel.** Previously a `SIGKILL`ed holder wedged every reader for the full stale window (30 s store, 120 s start). The test spawns a real child that takes the lock, `SIGKILL`s it, and asserts the lock is free immediately — the kernel's death-release is what is exercised, not a rule. | `a_killed_holders_lock_is_free_at_once`, which reads a `held` announcement from the child before killing it so the kill cannot land before it holds anything. | — | — |
| 2026-12-15 | **`O_CLOEXEC` is load-bearing on the start lock, not theoretical.** `flock` rides the open file description, so an inherited descriptor keeps the lock alive in a child that has no business holding it; the node-start critical section *spawns the node*, so without the flag the spawned node would inherit the description and the lock would outlive the release that was meant to free it. | The flag is set on the single shared open, so both callers get it; it is stated in the module header rather than left to be rediscovered. | — | — |

**Observed vs unobserved.** *Observed*: the interleaving reproduces and every listed behaviour is
asserted by an in-crate test. *Unobserved*: the green suite — formatting was checked with a direct
`rustfmt` binary and compilation happens only in CI, so nothing here claims a passing gate before
that run reports.

**Non-coverage.** `jack_core::team::TeamFileLock` is deliberately untouched. It already holds a
`flock` description with `O_CLOEXEC` and is correct for a lock that must be held across a section;
this work is about the two locks that had the judge-then-unlink shape.
