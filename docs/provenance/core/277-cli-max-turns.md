# Provenance — core — the opt-in turn bound on the CLI (#277, slice 3)

**Jack's own design.** No reference source is cited: the reference CLI's turn bound is a harness
config value with no observable CLI surface, so there is nothing to measure against it. Every row
here is a fact about *this* tree, read at `edbf03b5` (branch `jack-core/277-max-turns`, parent =
main), before the change or at the named unit test.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-29 | **The shipped default is NO bound.** `AgentConfig::default()` sets `max_turns: None`, and the loop stops only when the value is `Some` (`is_some_and`), so an unchanged config runs until the model ends the turn or an interrupt aborts it. | Read at `edbf03b5`: `crates/jack-core/src/agent.rs:149` (default `None`) and `:1613` (the `TurnOutcome::MaxTurns` stop, gated on `Some`). | — | — |
| 2026-10-29 | **Both production CLI construction sites passed `None`, and the interactive lead loop is served by them.** Before this slice, neither the `-p` launch nor the held/interactive pickup set the field, so every launch inherited the unbounded default; the interactive driver's own `AgentConfig` (the sub-agent runner's base, at `crates/jack-cli/src/interactive.rs:629`) is not the lead's turn loop. | Read at `edbf03b5`: the two `Launch` literals in `crates/jack-cli/src/main.rs`, `Launch` in `crates/jack-cli/src/turn.rs` (no `max_turns` field before this slice), and `crates/jack-cli/src/interactive.rs:629,734` (the `agent_config` clone goes to `agent_tool_runner`). | — | — |
| 2026-10-29 | **The stop path is already witnessed, non-vacuously.** `max_turns_bounds_the_loop` drives a loop with `max_turns: Some(2)` and asserts the `MaxTurns` outcome, so a bound set through the flag stops where the field says; this slice adds only the CLI surface that can set it. | `crates/jack-core/src/agent.rs:6262` (`max_turns_bounds_the_loop`), pre-existing at `edbf03b5`. | — | — |
| 2026-10-29 | **The flag's resolution is observable without a live model.** `--max-turns <n>` rides the `Launch` into both construction sites and the interactive pickup; the hidden `--dump-max-turns` state surface prints `unbounded` when absent and the value when set (JSON form `{"max_turns":n}` / `{"max_turns":null}`). Absent the flag, every run is byte-identical to `edbf03b5`. | `crates/jack-cli/tests/cli.rs`: `dump_max_turns_defaults_to_unbounded`, `dump_max_turns_passes_the_flag_through`, `max_turns_missing_argument_is_the_documented_diagnostic`. | — | — |

**Scope of this slice / non-coverage.** The flag is **opt-in only**: it changes nothing unless
passed, and no default is chosen for it here — picking a shipped bound (or not) is the product
decision this slice deliberately leaves to the operator. The bound is the lead's turn loop; the
sub-agent runner's base config stays `None`, so a sub-agent is not bounded by the lead's flag.
