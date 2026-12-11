# Provenance — tui / a session's waits are counted and aged (#91)

Observation-backed provenance for **shape 6** of #91 (gl#869): the supervisor's own catch list of
stall shapes Jack had to be told about by hand. Every row below is a live fault the supervisor
caught from OUTSIDE the session, because Jack caught it from nowhere. **Jack's own design, not an
observation** — no reference execution was performed for any row.

The shape: a session sitting at its prompt behind an unfinished wait is **indistinguishable from a
wedged one**. Nothing on screen names the wait or says how long it has been held, so the only
instrument was a supervisor polling the pane.

Audited first, against `origin/main` at `cbbe94332`, to avoid re-fixing what had shipped. Four of
the night's shapes were already closed there and are NOT reimplemented:

| Shape | Already on main at `cbbe94332` |
|---|---|
| a watch that fires `stalled` never waking the lead | `Verdict::is_news` includes `Stalled` (`crates/jack-tools/src/watch_output.rs:215`); `watch_relay::notifier` deposits the verdict on the session channel **then** fires the wake; `Seen::report` folds only an IDENTICAL repeat, keyed on verdict *and* evidence, so a stall can never be swallowed as a repeat of the silence before it (`watch_output.rs:686`) |
| a turn ending on an empty reply with a queued message | #129 keeps the queued prompt (`crates/jack-cli/src/interactive.rs:5784`, `docs/provenance/tui/129-queued-prompt-survives-empty-reply.md`) |
| an in-turn sleep poll instead of a wait | `crates/jack-cli/src/wait_convert.rs` converts a refused wait into a watch |
| a relay postponed forever by a trickle of task events | #552's `RELAY_COALESCE_CEILING` bounds the total coalesce wait (`interactive.rs:3895`) |

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-22 | **The waits the session holds are published on every idle pass, from all three sources — a watch, a monitor and a background agent.** The row is the one vitals check with neither a host nor a file behind it: the waits are the session's own, and `run_all` is a free function with no session handle, so the session feeds a process global instead of the check reaching for state it cannot see. One lock per source, and only while idle — a turn publishes nothing, because a turn is not a wait. | the supervisor's 15-minute idle catch, with the pane silent as to the reason; `waits_registry`/`monitor_relay.live()`/`live_background()` read from the idle pass in `crates/jack-cli/src/interactive.rs` | `docs/spec/tui/live-status.md` | `check_active_waits` wiring in `run_all` |
| 2026-11-22 | **An unpublishe wait set SKIPs, distinguishing "no session" from "a session with no waits".** `None` means nothing ever published and a standalone `jack vitals` cannot see the session's registries; `Some(vec![])` is a session stating it waits on nothing. Reporting the first as a quiet PASS would claim a measurement that never happened. | the same free-function constraint: a second `vitals` process has no handle on the first session's registries | `docs/spec/tui/live-status.md` | `no_published_waits_skips_rather_than_passing`, `a_session_waiting_on_nothing_passes` |
| 2026-11-22 | **A wait past `JACK_ACTIVE_WAIT_WARN_SECS` (default 15 min, the supervisor's own threshold) WARNs, and the OLDEST wait is named first.** A WARN and not a FAIL because a long wait is frequently legitimate — CI, a build, a slow model — so the row's job is to make the reason legible, not to judge it. Oldest-first puts the likeliest stall at the head of the line. | the threshold itself is the interval the supervisor had to catch by hand; `operator ruling, restated in this brief` | `docs/spec/tui/live-status.md` | `a_wait_past_the_threshold_warns_and_names_the_oldest_first`, `a_young_wait_passes_and_is_named` |
| 2026-11-22 | **Waits beyond the four shown are counted (`+N more`), never silently dropped.** The count and the ages in one line have to agree, or a buried six-inch-deep backlog reads as four. | the #125 `held-backlog` row's same discipline, applied here | `docs/spec/tui/live-status.md` | `waits_beyond_the_cap_are_counted_in_the_line` |

**Why a distinct `humanise`, not `humanise_age`.** `humanise_age` is hour-granular and prints `0h`
for anything under an hour — precisely the waits this row exists for. The wait formatter reads
minutes under the hour and switches to `h m` above it.

**Residual, not closed here.** A report that lands while the operator has a non-empty composer is
deliberately held until their turn ends (`interactive.rs:4090`), which is the behaviour of record;
the wait row is what makes such a hold visible meanwhile.
