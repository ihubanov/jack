# Provenance — agents — #700 one automatic continue after a spent transport ladder

**Provenance class: `observed`.** The trigger is a real trace: the operator's spec lane
(`~/.jack/debug/jack-3685519.txt`, 2026-12-21 12:21Z-14:18Z UTC) ended **9 turns** on
`action=end-transport` after walking the whole 7-step ladder (`4 × action=retry` then
`3 × action=escape-empty`, ~188-208 s of wall time) and then sat idle until a human nudged it — even
though in **6 of those 9** the very next model call succeeded within 5-35 s of the ending. The gap
from each `action=end-transport` to the next SUCCESSFUL model call was: 12:21:34 -> 6.6 s;
12:24:17 -> 181.0 s; 12:27:10 -> 7.5 s; 13:17:39 -> 23.0 s; 13:22:11 -> 34.7 s; 13:26:13 -> 630.6 s;
13:40:14 -> 660.2 s; 14:03:21 -> 17.5 s; 14:18:23 -> 5.2 s. Two of the nine sat through a ~10 min
outage with a human nudge in between. The ladder simply stopped too soon.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **After the fast ladder (4) and the escape ladder (3) are spent, an UNATTENDED or HEADLESS run gets ONE automatic continue with a longer backoff instead of ending the turn.** The wait is `EMPTY_TRANSPORT_RECOVER_MS` (120 s, jittered), one rung only (`EMPTY_TRANSPORT_RECOVERIES_MAX = 1`), and the arm sits after the escape arm so it only runs once the WHOLE ladder is spent. The continuation re-uses the shipped `EMPTY_ESCAPE_RETRY` text merged into the trailing user turn (never a second user turn), and the new `action=continue-transport` line carries `recovery=n/1` plus `wait=` so the rung is countable. | The retry/escape arm pair in `crates/jack-core/src/agent.rs:8143-8195`; graded by `crates/jack-core/tests/transport_recover_700.rs` — `a_burst_longer_than_the_ladder_auto_continues_and_recovers` asserts the turn spends exactly `1 + TRIES + ESCAPES + 1` model calls, lands the recovery's `"ok"` text as a `EndTurn`/`Success`, and keeps the transcript alternating; `a_headless_burst_longer_than_the_ladder_auto_continues` pins the `headless` half of the gate. | `docs/spec/core/post-stream-recovery-empty-burst-unattended.md` §3.1, §3.5 | `crates/jack-core/tests/transport_recover_700.rs` |
| 2026-12-21 | **The ending now names the attempt it spent, and an ATTENDED turn is byte-for-byte unchanged.** On a permanent outage the turn still ends `BudgetExhausted { budget: EMPTY_TRANSPORT_BUDGET }`, but the `action=end-transport` line gained `recoveries=n/1`, so an ending after the auto-continue is countable rather than identical to one before it. The whole arm is gated on `unattended \|\| headless`, so an interactive session keeps the shipped ladder only: no escape, no auto-continue, no extra call. | `the_auto_continue_is_spent_only_once_and_the_ending_names_it` in `crates/jack-core/tests/transport_recover_700.rs` asserts the bound (calls = `LADDER_CALLS + 1`), the ending carries `recoveries=1/1` and `retries=4/4 escapes=3/3`, and the `action=continue-transport` line exists once; `an_attended_transport_burst_still_ends_without_an_auto_continue` pins the attended control at `TRIES + 1` calls and the shipped ending; the schedule constants are pinned by `agent::tests::the_single_transport_recovery_wait_outlasts_the_measured_blip` (`crates/jack-core/src/agent.rs:32761`). | §3.5, §3.4 | `crates/jack-core/tests/transport_recover_700.rs` |

**Non-coverage.** The 20 %-margin / cost-tie-break questions belong to the done-or-continue domain and
are untouched. `EMPTY_ESCAPE_ROUNDS` and the fast ladder (#621) are unchanged — the recovery is a rung
above them, not a replacement. The out-of-band stall notice (#§3.4) still fires on the ending when the
recovery is also spent. The measured bursts were grouped with a 120 s adjacency window, so step counts
and spans for the tight clusters are inflated; the per-burst end times, next-ok times and gaps are
the exact numbers this fragment cites.
