# Provenance — dynmem — an explicit `JACK_DYN_MEM_DEBUG_FILE` wins over `--debug` (#517)

**Jack's own design, established by reading Jack's own tree and by a unit test.** Nothing here is
ported or observed from the reference CLI. The defect is operator-reported at #517: `--debug`
unconditionally published its flag-derived sink path into the process environment, overwriting a
non-empty `JACK_DYN_MEM_DEBUG_FILE` the operator had already set, so the dynmem tier's diagnostics
went to the flag path instead of the operator's chosen file. **Compiled in CI only — this host
never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-09 | **PRIMARY: an explicit non-empty value wins over the flag-derived default.** `debug_file_env_is_unset` returns `false` for a non-empty value and `true` for unset/empty; the `--debug` sink block calls `set_var` only when it is `true`. `jack_config::env_first_set` already skips empty values, so a resolved value at that point is a non-empty operator choice and is never overwritten; an unset or empty value is still filled by the flag path. | Read at the branch point in `crates/jack-cli/src/main.rs` (`debug_file_env_is_unset` and the guarded `std::env::set_var`); graded by `debug_env_tests::explicit_wins_and_only_an_unset_or_empty_slot_is_filled` (explicit preserved; `None` and `""` filled). | — (Jack-internal rule) | — (unit fixture) |

**Non-coverage.** The startup debug line and the provider/agent sink installation still follow the
`--debug`/`--debug-file` path; #517 governs only the env publication that the dynmem tier resolves
its own sink from, not the flag's own sink file.
