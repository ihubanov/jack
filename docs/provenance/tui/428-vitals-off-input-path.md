# Provenance — tui — #428 vitals off the input path

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | `run_fast()` emits one `--debug` line per check — `vitals: fast check \`<name>\` <n> ms (level <Level>)` — through `jack_provider::debug::log`, so a resume log attributes the startup pass to the individual check that costs the time. The startup pass also no longer runs inline on the input path: `startup_line_once()` runs on its own `jack-startup-vitals` thread and the `jack ready` boundary joins it from the notice-settle hook, so the composer takes a key while the pass is still reading the store. The per-check timing was added FIRST (so the attribution exists before any behaviour changes), then the pass was moved off the input path with the hold seam below as the discriminator. | **Observed** from the #428 breakdown: `vitals` is the largest median step on resume at 24.5 s, and `run_fast()` (vitals.rs:962) ran its ten checks in one flat sequence with no per-check timing, so no resume log could name which check held the seconds. Gate `gate926` is the pinning test: with `JACK428_HOLD_VITALS` holding the pass at its ready file, the composer accepts a key and the byte echoes in the composer row; before the change the pass sat between the key reader and the event loop, so the key queued and never painted. | — (no spec page; startup path only) | `crates/jack-cli/tests/tui_pty.rs::gate926_the_startup_vitals_pass_does_not_hold_the_composer` |

## Non-coverage (state honestly)

- The per-check millisecond costs were measured on the Jetson against a COPY of its real
  `~/.jack` (209 MB, 322 chunks in `dynmem/chunks.jsonl`): `index-fresh` 17 ms (Fail),
  `transcript-vectors` 1 ms (Skip), and 0 ms for the other eight. That is the measured
  attribution on that store, NOT the operator laptop's: the laptop lane is ~17k chunks and is
  the only host that can reproduce the 12.7 s `transcript-vectors` figure. On the Jetson
  store `transcript-vectors` returned Skip, so this change proves the timing lines are emitted
  and the pass is off the input path, not that the laptop's dominant check is the same one.
- The measurement needs the workspace trust-recorded first: `jack --debug-file … --print` on an
  untrusted tree exits at the trust gate before any vitals pass, which is what the first
  Jetson attempt did (empty timing block, rc=1). Recorded trust, the same command then emitted
  all ten lines.
- The startup pass is joined inside the notice-settle hook, so when `JACK_SESSION_SETUP_OVERLAP`
  is explicitly turned OFF (the opt-out) the pass runs on the caller's thread again, exactly as it
  did before this change. That is the documented opt-out path, not a regression.
- `run_all()` (the explicit `jack vitals` command and in-session `/vitals`) is unchanged: it is not
  on the startup path and is allowed to be slow.
