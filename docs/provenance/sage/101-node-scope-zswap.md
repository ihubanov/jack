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
