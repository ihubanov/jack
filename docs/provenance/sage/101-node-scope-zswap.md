# Provenance — sage — #101 the node scope's unexplained kernel memory is zswap

**The observation.** On the operator host, the live `jack-sage-node-00308bab0e7a62e2-…-0.scope`
(13.5 h old, `MemoryMax` 8589934592) read `memory.current` 6,692,151,296 against `memory.peak`
8,600,764,416 and `memory.events max 838280` — pinned at the wall, reclaiming continuously. The
breakdown attributes almost none of it to a leaf key, which is exactly the reported shape:

| bucket | bytes |
|---|---|
| anon | 3,085,897,728 |
| file | 155,168,768 |
| **kernel** | **3,420,422,144** |
| of which slab | 3,697,552 (of which reclaimable 2,705,128) |
| of which pagetables | 24,346,624 |
| sock / vmalloc / kernel_stack / percpu | 0 / 0 / 802,816 / 480 |
| shmem | 20,987,904 |

So the answer to "page cache, sockets, tmpfs?" is **none of them** — page cache is 155 MB and
sockets are zero. `memory.zswap.current` was **3,391,564,035**, within 0.9 % of the 3,420,422,144
kernel bucket and of nothing else (`memory.swap.current` 7,391,367,168; `zswapped` 3,589,165,056;
zswap device enabled with `max_pool_percent` 25). The unexplained kernel memory is
zswap-compressed pages charged back to the cgroup. `memory.zswap.max` and `memory.high` were both
`max`, so the scope had no bound on either lever.

**Already merged, and why the live host still shows the fault.** #916's remedy is on `origin/main`
at `79c4c2b56` (2026-12-10 18:10): `NODE_SCOPE_MEMORY_HIGH_*` at 3/4 of the cap and
`NODE_SCOPE_MEMORY_ZSWAP_MAX_*` at 1/2, both emitted from the cap in `scope_command`, the zswap one
gated on `MEMORY_ZSWAP_MAX_MIN_VERSION` 254 so a systemd that lacks the property is not handed it.
The live scope has neither, because **the running binaries are dated 12:42 the same day** — 88
minutes BEFORE the fix landed — and `strings` on `.local/opt/jack/bin/jack` finds **zero**
occurrences of `MemoryZSwapMax`. No newer binary is staged. The fix is merged and the fault is
still live: nothing restarted a node onto it, which the commit itself flags as unverified.

**Proof the lever works on this host** (systemd 259.9, so the ≥ 254 gate passes), on a throwaway
scope with the product's own numbers: `systemd-run` accepted `--property=MemoryHigh=6442450944
--property=MemoryZSwapMax=4294967296`
and the kernel applied both exactly (`memory.high` 6442450944, `memory.zswap.max` 4294967296, and
`systemctl show` agreeing on all three). A rejected property costs the WHOLE scope, so acceptance
had to be shown rather than assumed.

**What the soft limit buys, measured.** An 800 MB anon hog in throwaway scopes under a 256M cap,
`MemoryHigh` at 192M and `MemoryZSwapMax` at 128M against the same cap unbounded: the control sat
at the wall (current 268,206,080, high `max`), the bounded arm was held BELOW it (current
200,798,208, high 201,326,592) and flat across ten samples — the soft limit makes the kernel
reclaim before the wall instead of only at it. **Calibration: at this scale the zswap BOUND never
bit** — `memory.zswap.current` reached 4,326,798 against a 128M bound, and the control's was
3,944,992, so both arms wrote pages back to the device rather than accumulating a compressed
charge. The soft-limit half is demonstrated; the `MemoryZSwapMax` half is shown to be ACCEPTED and
APPLIED, not shown to clamp a charge that large. The 3.4 GB on the live host is what a real
unbounded node accumulates over 13.5 h, which this 20 s probe cannot reproduce.

**The gate was falsely red on any healthy node.** `ops/sage-node-scope-gate.sh` run live named
check **2/4 placement** — the node in a `vte-spawn…scope` — while `/proc/<node pid>/cgroup` named
the node's own scope. `json_field` was a bare first-match `grep`, and the sentinel serializes
`"attachers":[{"pid":…}]` BEFORE its top-level `pid` (#920 adds an entry per attach), so it
returned an ATTACHER's pid — an ordinary `jack` in its terminal scope. The gate therefore reds on
every node that has ever had an attacher, on a completely healthy placement. Fix: strip innermost
`[…]`/`{…}` until the document stops changing, leaving only top-level scalars; the enclosing braces
must come off FIRST, because otherwise the pattern eventually matches the top-level object itself
and deletes the whole document (that is what happened on the first attempt — all ten fixtures read
`NO 'scope' field`).

**The fixtures.** `withattachers` is the healthy node with attachers ahead of `pid` and must PASS;
`attacherlist` has the same shape but a top-level pid genuinely in an attacher scope and must stay
RED, so the strip cannot paper over a real one. Self-test now 11 seeded violations red for their
own reasons plus both positive arms.

**Not changed.** The lease/attacher logic, the cap and `OOMPolicy`, and the #603 watchdog.

---

## The second visit: the premise had moved, and the real defect is a stale scope

Re-measured on 2026-12-12, read-only, same host. Node pid 414009 in
`jack-sage-node-00308bab0e7a62e2-…-1.scope`, up since 2026-12-11 14:55. **The 5.6 GB kernel
bucket is not there now:** `memory.current` 937,897,984 against `memory.max` 8589934592, with
`memory.peak` 2,373,300,224 — it has never been near the cap. `kernel` is **7,335,936 (0.8 %)**;
the bulk is `anon` 754,139,136 (80 %) and `file` 177,295,360 (19 %), and `smaps_rollup` agrees
(`Anonymous` 645,832 kB, `Private_Dirty` 645,844 kB of a 703,620 kB RSS — the node's own heap).
`sock` and `shmem` are **0**, `slab` 2,897,832, `memory.events` `max 0` / `oom_kill 0`, and
`journalctl --user` over 6 h has zero oom-kill lines. So the answer to "page cache? slab? tmpfs?"
is again none of them — and the best reading of the round-one figure is that it was taken while
the judge was resident, since the judge is absent now (`pgrep` for `ollama`/`llama-server` empty)
and a scope holding only the node has nothing to compress.

**What the scope actually carries** (`systemctl --user show`, and the transient unit's `[Scope]`
section, which has `MemoryMax` alone):

```
MemoryMax=8589934592   MemoryHigh=infinity   MemoryZSwapMax=infinity   MemorySwapMax=infinity
```

That is the exact state #916 removed. It is not a wiring gap: the installed `jack` carries the
property (`strings` finds `property=MemoryHigh`), systemd is 259 past the 254 floor, and the unit
was built by a launcher that predates the fix — `/proc/414009/exe` is
`~/.local/opt/jack.prev/bin/sage-gui (deleted)` and the installed binaries are dated 35 minutes
after that launcher started the node. The fix is on disk and out of force, which is the same gap
the first visit recorded, now with the mechanism named: an UPGRADE cannot reach a unit that is
already running.

**Jack side.** The limits are derived once, in `node_scope_limits`, so the repair cannot drift from
a start, and an attach re-applies them to the live unit with `systemctl set-property` — the cgroup
changes at once, no brain reload. The trigger is the measured value, not a written expectation:
`MemoryHigh` and `MemoryZSwapMax` are repaired only when they read `infinity` (systemd's `max`/`0`
also count), so a finite limit of the operator's own is treated as a decision and left alone. A
refused `set-property` is said once through the `node-restart` cause and the attach proceeds, since
the node is already up and answering.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | A live node scope built by a pre-#916 launcher carries `MemoryHigh=infinity` and `MemoryZSwapMax=infinity` while the fixed launcher is the one on disk; the node keeps running and never re-applies them. | `systemctl --user show <unit>` and `/proc/<pid>/exe` on the running node | — | — |

| Date | Behavior | Established by (Jack implementation) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | An attach repairs the live scope's `MemoryHigh`/`MemoryZSwapMax` from the same derivation the start path uses, once, and only where the value is still infinite. | `sage_node::tests::the_repair_issues_the_numbers_a_start_would` | — | — |
