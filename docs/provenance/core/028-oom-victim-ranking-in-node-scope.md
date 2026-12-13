# Provenance — core — the OOM killer spends the judge before the node (#28)

#28 fixed the node and its judge sharing the FIRST LANE's `MemoryMax` scope. Most of that landed
before this change: the node is wrapped in its own `systemd-run --user --scope`
(`jack-sage-node-<installid>-<stamp>-<seq>.scope`, `MemoryMax=8G`, `MemoryHigh=6G`,
`MemoryZSwapMax=4G`, `OOMPolicy=continue`) by `spawn_and_wait`, so the judge the NODE spawns sits in
that same own scope rather than in the lane's. What the wrap does NOT do is decide WHO dies once the
scope's cap is reached — so this fragment records the measurement that made that gap real, and the
ranking that closes it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | **OOM ranking inside the node's scope is set explicitly, so a cap that runs out spends the judge and not the node.** `demote_scope_members_except` reads the unit's pids from `cgroup.procs` (path from `systemctl show -p ControlGroup`, not a name walk: it is the cgroup the OOM killer chooses within, and the node forks its judge into it) and writes `oom_score_adj` per pid — `1000` for every member, `200` for the node. Two call sites: after readiness, and on attach via the sentinel (`demote_from_sentinel`), because the judge is spawned by the NODE later and an upgrade only ever attaches. Best-effort and silent — the node is already serving. | **The tie, measured live:** the running node (pid 3774312) and its judge (pid 2478791) both carried `oom_score_adj` **200**, the kernel default, so nothing ranked them and victim choice fell to size alone — the node was as killable as the judge, and losing the node is what drops recall to `keyword_only` fleet-wide. **The property is NOT available on a scope:** `--property=OOMScoreAdjust=-500` is refused `Unknown assignment` by `systemd-run --scope` on BOTH systemd 249 (jetson-agx-orin) and 259 (the laptop), and `systemctl --user set-property` refuses it identically — so it could not simply join `MemoryMax` in `scope_command`. **Lowering needs privilege:** `echo -500 > /proc/<pid>/oom_score_adj` failed (`permission denied`, value stayed 200) while `echo 700` succeeded, so the node keeps the default and members are RAISED instead. | `docs/spec/core/node-scope.md` | — (`crates/jack-cli/src/sage_node.rs`) |

## Unit tests

Both in `crates/jack-cli/src/sage_node.rs`'s `mod tests`, `#[cfg(unix)]`:

- `the_node_is_the_most_protected_member_of_its_scope` — asserts the RULE, because the plausible
  bug is a reversed comparison (`NODE < MEMBER`, and `NODE >= 0` so it needs no
  `CAP_SYS_RESOURCE`). A reversal compiles and reads as working while changing nothing.
- `demoting_writes_the_ranking_to_a_real_pid` — exercises the kernel write path against two real
  `/proc` entries (this process as the "node", its parent as the "judge"), restoring the parent's
  original value afterwards.

**Both facts are ALSO compile-time asserts beside the constants** (`const _: () = assert!(...)`),
and the runtime test keeps a runnable witness via `std::hint::black_box`, so the comparison is not
a constant expression and `clippy::assertions_on_constants` stays quiet. Proven both ways on the
Jetson: the original bare-`assert!` form REDs `clippy --all-targets` with exactly the two findings
at sage_node.rs:14056 and :14061, and the `black_box` form lints clean.

**Measured, on the real base `e5094a218`:** `cargo fmt --all --check` clean, all 113 `sage_node`
tests pass, and all FOUR CI clippy legs clean — `--workspace --all-targets` (the leg that was red),
the `–p jack-dynmem -p jack-provider -p jack-core --features live-transport` leg, the
`--workspace --all-targets --features jack-tui/tui` leg, and `-p jack-cli --features tui`. Ran on
jetson-agx-orin against the exact base commit — not CI, which was infra-down (every job failing in
2s with zero steps and no runner, identically on `main` at the same base). The prompt falls back to
the slot when `pid` does not fit `u32`, rather than passing `0`: `0` matches no member, so the node
would have been demoted ALONGSIDE the judge — the exact tie this removes.

**Still UNMEASURED:** `scope_member_pids`'s `ControlGroup` read — no test creates a real transient
unit, so it rests on the live shape recorded above.
