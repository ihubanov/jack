# Provenance — core / untrusted-origin latch debug trace (#431)

Observation-backed provenance for the #431 latch-trace follow-up. The behaviour is **Jack's own
untrusted-origin latch and its own `--debug` log**: the observation is the `sec_prompt` slot-hash
attribution recorded on #431 (a mid-turn recall arming the latch was invisible in the log) and the
tree's own write points after the change. **No reference source was read.** Every row below is
established by the issue text, a real `--debug` reading, or the test added with this change.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **The latch was invisible, so the #431 attribution could not name the channel.** A recalled block arriving mid-turn armed the #419 latch and emptied the brief, but no line recorded that it happened: the next measurement could only read the refusal, never the arming site. `note_untrusted` now writes one line when the latch **arms** (`event=arm`) or **upgrades** its channel (`event=upgrade`), and the per-turn reset writes one when it **clears** (`event=clear`) | The #431 attribution (a recall arming mid-turn); `note_untrusted` (`crates/jack-core/src/agent.rs`), the per-turn reset in `run_with_inner` (`crates/jack-core/src/agent.rs`) | `docs/spec/perm/permission-model.md` §3 | `crates/jack-core/src/agent.rs` — `the_untrusted_origin_latch_writes_a_debug_trace` |
| 2026-12-21 | **Channel and count only — never the paths.** The line carries the `TurnOrigin` variant and the number of named paths (`named=`), never a path or its text, so a debug log can name which channel armed without leaking what the untrusted input named; the test asserts the named path string never appears on the line | `crates/jack-core/src/agent.rs` (`the_untrusted_origin_latch_writes_a_debug_trace`, the `canary-431.txt` absence assertion) | `docs/spec/perm/permission-model.md` §3 | `crates/jack-core/src/agent.rs` |
| 2026-12-21 | **The line is emitted outside the latch mutex.** The latch holds `untrusted_origin` across its merge; the line is formatted inside the guard (the state it reports is only consistent there) and logged after the guard is dropped, so the debug sink's file I/O never blocks a tool call | `crates/jack-core/src/agent.rs` (`note_untrusted`, the `drop(current)` before `debug::log`) | `docs/spec/perm/permission-model.md` §3 | `crates/jack-core/src/agent.rs` |
