# Provenance — perm / a verifier may read the tree (#118)

Observation-backed provenance for the verification posture's read-only command set
(`crates/jack-perm/src/verification.rs`). **Jack's own design, not a reference observation** — the
fault is an observation, taken from a TB4 job's debug log, but the fix has no reference counterpart.

The fault as observed: a verification sub-agent on TB4 (`bun-sourcemap-leak`, Jack 0.2.3008,
`agent=subagent-0`) had **nine Bash calls refused with `failure=confinement` in 2 s**, every one an
ordinary read-only command in the task's own tree, e.g. `cd /app && wc -l scripts/release.ts && sed
-n '1,200p' scripts/release.ts` and `grep -rn … /app/dist`. Refusal durations were 0–2 ms, so the
match was pre-exec policy, not execution. The grep was precisely the check that would have caught
the task's five failing assertions. Every command involved is read-only, and so are the commands in
the table below; the tree offered no way to express them.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-08 | **The observed fault: the verification posture refuses plain text filters.** `sed -n`, `awk` and `sort` were not in `READ_ONLY_COMMANDS`, so `classify_command` fell through to `Refusal::Unrecognised` and every call was confined. Nine calls went this way on TB4 in two seconds, straight into the tool budget the run then died on. | TB4 debug log, the `failure=confinement` lines with `agent=subagent-0`; `classify_command`'s unrecognised tail in `crates/jack-perm/src/verification.rs` | `docs/spec/perm/permission-model.md` §3.3 | `crates/jack-perm/src/verification.rs` |
| 2026-12-08 | **The flag-less forms are allowed; the writing ones stay refused.** `VERIFIER_READ_ONLY_COMMANDS` allows `sed`/`awk`/`sort`, and `VERIFIER_WRITE_FLAGS` refuses `sort -o`/`--output` as a project write. `sed -i` needs no entry there — `is_mutation` already catches it — so one rule owns it and the two cannot drift out of step. `uniq` is left out because its write form is positional, which a flag comparison cannot see; `awk`'s `print > "file"` remains the standing hole. | `writes_via_flag` and `is_verifier_allowed` in `crates/jack-perm/src/verification.rs`; `is_mutation`'s existing `sed -i` arm | `docs/spec/perm/permission-model.md` §3.3 | `a_verifier_may_sed_and_filter_the_tree_without_a_confinement_refusal` |
| 2026-12-08 | **The widening is the verification posture's alone.** `Explore`/`Plan` keep the narrow list — the verifier's extra commands live in their own constant precisely so the shared `READ_ONLY_COMMANDS`, which a test pins against widening, is untouched. | `the_verifier_only_commands_do_not_widen_the_read_only_agents` asserts no name is in both lists | `docs/spec/perm/permission-model.md` §3.3 | `the_verifier_only_commands_do_not_widen_the_read_only_agents` |

**Not claimed.** The classifier still cannot see inside `awk`'s `print > "file"`, a `$( … )`, or a
backtick form; those were holes before this change and remain holes after it. The change adds the
text filters the observation named and does not attempt a general shell parser.

**Discrimination.** `a_verifier_may_sed_and_filter_the_tree_without_a_confinement_refusal` carries
all six observed command shapes plus the two writing forms. It runs against the verification engine,
so it reds on the pre-fix tree at the first `sed -n`.
