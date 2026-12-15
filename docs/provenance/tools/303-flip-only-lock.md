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

**A released lock is not instantly free in a PARALLEL suite, and that is not a lock defect.** Measured
on the CI runner first, then reproduced locally before any change: the suite's own killed-holder test
`Command::spawn`s a child, and `fork` dups **every** open descriptor in the process into that child;
only `execve` lets `O_CLOEXEC` close them. A spawn racing another test's `drop` therefore holds that
test's lock across its exec, so a post-drop "it is free now" assertion lands inside the window.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **Serial passes, parallel fails: the fork/exec window, not a leak.** The same binary is 0/40 failures for the aged test run alone and 0/40 in a fixed pair, yet the killed-holder test paired with it fails 2/10, and skipping the killed-holder test is 0/6 green across the whole file. A `flock` on a released description is genuinely free; the child's inherited dup is what answers `EWOULDBLOCK`. | Counted on the Jetson with the built test binary at `--test-threads=1` (580 passed x3) versus the default count; `--skip a_killed_holders` 0/6, then the two-test pair 2/10 reproducing the CI line verbatim. | — | — |
| 2026-12-15 | **The post-drop assertions poll out the window instead of assuming it is closed.** `wait_until_free` retries every 2 ms to a 5 s deadline and returns the taken lock, so a real leak still fails rather than hangs and no fixed sleep is involved. Both `the_first_holder_wins_…` and `an_old_lock_…` use it; the store's `Lock::take` already retried internally. | The previously failing pair went 0/15 after the change, and the full `jack-tools` lib suite is green at the default thread count. | — | — |
| 2026-12-15 | **The killed-holder child `exec`s its sleeper.** `sh -c "... && sleep 60"` FORKS the sleeper, so SIGKILLing the shell released nothing — the forked grandchild still held the inherited fd. With `exec sleep` the killed pid is the only holder, and `wait` reaps before the single non-blocking try. | Isolated from the CI message first (child never reaped vs fd held), then by the pair counts above. | — | — |

**Non-coverage.** `jack_core::team::TeamFileLock` is deliberately untouched. It already holds a
`flock` description with `O_CLOEXEC` and is correct for a lock that must be held across a section;
this work is about the two locks that had the judge-then-unlink shape.
