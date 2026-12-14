# Provenance — recall latency was unmeasurable from the debug log (#270)

**Measured, not ported.** The observation is about Jack's own `--debug` log shape on the fleet's
SQLite A/B build, not about a source tree: both recall paths logged what they did and never how long
it took, so the comparison #258/#271/#272 exists to enable had no measurement behind it.

Window **2026-12-14 04:00–04:12Z**, on **0.2.3603** (`66cb280`) lanes `3083565` (core), `3083945`
(architect), with **0.2.3573** lanes `2713471` and `2713782` as the before-side. All counts are
`grep -c` over `~/.jack/debug/jack-<pid>.txt`; nothing was written to `~/.jack/dynmem`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **The recall line carries no duration.** The mid-turn recall logs a fixed string, `jack-sage-recall: records via hybrid` — outcome and lane only, no `in <N> ms`. Lines matching `jack-sage-recall` **and** `in [0-9]+ ms`: **0**, across 101 sampled lines on both builds (49 on 3603, 101 on 3573 across two lanes). | `grep -cE 'in [0-9]+ ms'` over the `jack-sage-recall` lines of all three logs: 0. | — (measurement) | — |
| 2026-12-14 | **Not a regression — 0.2.3573 is identical.** The gap predates the SQLite switch, so it blocks the A/B rather than being introduced by it. | Same count on the 3573 lanes (2713471, 2713782): 0. | — | — |
| 2026-12-14 | **`refresh records via … in N ms` is a different call and only a proxy.** It carries ms (3603 n=48, med 2668) and trails the recall line it sits near by ~0.5 s, so its number times the record refresh, not the recall. Before #270 every recall-latency claim had to be made from it. | Line order in `jack-3083565.txt`: `jack-sage-recall` at 04:00:30.742Z, `refresh records via hybrid in 2941 ms` at 04:00:31.250Z. | — | — |
| 2026-12-14 | **The local (JSONL) recall side already reported hits but never its store or its cost.** `[dynmem] recalled:` carried `total`/`pins`/`done`/`inject`/`qexpand` — so hits were partly measurable — with no `hits=`, no `backend=` and no `ms=`. `total` is the POST-merge count (pins and standing added), so it is not the store's own answer either. | Field list of the emitted line, `crates/jack-dynmem/src/debug.rs`; a live sample `total=7 pins=1 done=1 inject=2 qexpand=1`. | — | — |
| 2026-12-14 | **`migration.json` cannot supply the backend either.** It froze at `imported:0`/`count:0`/`state:"running"` with an mtime 877 s stale while `chunks` climbed 10,573 → 12,958, so a reader cannot tell the store in use from it (filed as #269). | Read-only `jq` on the record beside `select count(*) from chunks` over the same window. | — | — |

**Observed vs unobserved (#270).** *Observed*: absence of any latency field on the recall line, on
both builds; the refresh line's ordering and its status as a different call; the exact field list of
the local recall line and that `total` is post-merge. *Unobserved*: the actual recall-vs-refresh cost
split — no build logged recall duration, so the fix (`in <N> ms` on the line) is what first makes it
readable; the before/after numbers cannot be backfilled for the pre-#270 window.

**Shape the fix pins.** Both lines carry the duration on the line that already carries the outcome:
`jack-sage-recall: <status> via <lane> in <N> ms`, and `recalled: total=… hits=… backend=jsonl|sqlite
ms=… pins=…` — one bounded line, `hits` taken before the pin/standing merge so it is the store's own
answer, and the backend named from the configured `Backend` rather than inferred.
