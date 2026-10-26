# Provenance — sage — #311 one shared fixture installer (`tests/common`)

#301 made the last two in-place installers ETXTBSY-safe by copying the short-lived-`sh` helper
into each integration file it touched; the deliberate cost was four copies of the same helper.
This row records the follow-up that folds them into one file without changing either measured
harness's behaviour.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-25 | **One ETXTBSY-safe installer for the four integration suites** (#311, harness robustness — not a spec behavior): `crates/jack-cli/tests/common/mod.rs` holds the single `write_executable` — stage in a sibling file, `chmod 0755`, `rename`, all in a short-lived `sh` child — plus `write_executable_with_guard`, which takes a caller guard held from just before the installing child is spawned until the install completes. `sage_wipe_empties.rs`, `sage_later_agent.rs`, `sage_node_signal.rs` and `sage_setup.rs` each include the module (`mod common;`) and keep only their own `write_stand_in` / `write_fake_node` call; `sage_wipe_empties.rs` passes its file-local `fork_exec` lock in, so every install in that binary still runs inside the fork/exec window it took before the fold. `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` is unchanged and still reports on its own line, so the control's witness is not borrowed from a sibling suite. | `git grep -n 'set_mode(0o755)' -- crates` returns zero rows at the pushed sha; one `test` job runs all four suites plus the negative control, and the four named arms and the control's own `... ok` line are quoted from that job's trace on the MR. | — (harness, no spec page) | `crates/jack-cli/tests/common/mod.rs` |

**Non-coverage (declared, not claimed).** The fold is a source-shape change: it adds no new
assertion and widens no coverage. The suites' own non-coverage declarations (the real bundled
node is not exercised; the stand-in answers the board read) carry over unchanged.
