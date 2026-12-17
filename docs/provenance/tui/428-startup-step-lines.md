# Provenance — tui — #428 startup step debug lines

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-06-01 | The interactive startup path emits one `jack-startup-step: step=<name> phase=start` debug line before each startup step and one `jack-startup-step: step=<name> phase=end elapsed_ms=<n>` line after it, for: `vitals`, `sage-surface`, `hunch-smoke`, `vector-store-open`, `reasoning-window`, `skills-catalog`, `resume-transcript-load`, `agents-catalog`. Lines go to the existing `--debug` sink through `jack_provider::debug::log`, so a `~/.jack/debug/jack-<pid>.txt` resume log can attribute wall time per step; no behaviour is changed by this slice. | **Observed** from the #428 breakdown of the kai-agentic-fleet debug log (`~/.jack/debug/jack-3510166.txt`, Jack 0.2.3963, laptop load 50-60): the 19.3 s gap between `replaces_arm=on` and `#31 skills catalog` had no line in between, and the 23.4 s gap between `#31 skills catalog` and `#32 lessons` had no line; a second probe block ran twice (~10 s). This change adds the start/end lines only; the two gap causes are to be confirmed from a real resume log with these lines present before any behaviour changes. | — (no spec page; observability only) | `crates/jack-cli/src/startup_overlap.rs::tests::startup_step_lines_mark_the_start_and_end_of_a_step` |

## Non-coverage (state honestly)

- The two unlogged gaps were not reproduced on this branch: the brief requires them to be found
  from a REAL resume log on a loaded host (the operator laptop), which this change is the
  instrument for. Code reading identified candidate blocking calls inside the gaps
  (`session_surface()` calls `SageSurface::for_env` -> `sage_node::ensure()`, which can start a
  node for up to 3 x 30 s; `session_facts::compose` -> `skills::skills_section` ->
  `catalog_section_with`, and `DynmemStore::open` reading the vector store), but the cause is
  not declared fixed until the resume log confirms which step ate the seconds.
- The jetson-agx-orin node is not the operator laptop: it has no kai-agentic-fleet lane, a
  different load profile, and no 2 GB MX130; it can prove the lines are emitted and the tests
  pass, but the actual gap seconds can only be measured on the laptop.
