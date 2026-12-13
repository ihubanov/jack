# #83 item 8 — `no-local-builds` ships as a built-in skill

| Date | Change | Evidence | Spec | Files |
|---|---|---|---|---|
| 2026-12-13 | **`no-local-builds` becomes a bundled built-in skill (#83 item 8).** A gap audit against the installed 0.2.3417 found every other item of #83 already shipped; this one existed only as an operator's own `source` skill (`~/.claude/skills/no-local-builds/SKILL.md`), so a fresh user who never had it could not switch the policy on at all. The **tool-layer half already ships** — `crates/jack-perm/src/no_local_build.rs` refuses the build verb behind `local_build_forbidden`, gated on `JACK_LOCAL_BUILD` / `policy.local_build` (both declared in `ops/feature-switches.tsv:94-95`) — so the change is the missing *guidance* half, not new enforcement: the model is told where the build goes (commit, push, let CI run it, read the run's result) instead of only being refused. The body states the opt-in by name so the rule is not applied on a machine that never switched it on, names `cargo check` as the usual escape hatch (it feels cheap and compiles the dependency graph), carries the subagent-brief clause because a spawned dev agent otherwise builds, and points at `/ci-watch` for the watching half including its two rules — an empty check list is not green, and the pass/fail decision comes from the conclusion field rather than the log text. Kept generic per the #848 binding rule: no host, project or absolute path | `cargo test -p jack-skills --lib` (Jetson): `bundled_skills_are_compiled_in` and `bundled_skills_load_at_lowest_precedence` both move to the seventeen-name set with `no-local-builds` sorted between `keybindings` and `orchestrate`; the new `the_no_local_builds_skill_is_listed_and_trigger` pins registration, the `build`/`compile`/`test`/`ci` description axes, the `JACK_LOCAL_BUILD` + `policy.local_build` opt-in, the `/ci-watch` pointer, `cargo check`, and the four generic-freedom strings (`gitlab.com`, `github.com`, `localhost`, `/home/`) | `docs/spec/skills/skill-loader.md` §7.1, §7.2, §7.4 | `crates/jack-skills/bundled/no-local-builds/SKILL.md`; `crates/jack-skills/src/bundled.rs`; `crates/jack-skills/src/lib.rs`; `conformance/fixtures/skills/bundled-no-local-builds.meta.json`; `conformance/fixtures/skills/bundled-skills-registered.meta.json` |

## The observation

The audit is what established this, and it is worth recording because the answer was *almost*
"nothing is missing":

- `jack --dump-agents --json` → `test-writer`, `incident-debug`, `runbook-deploy`, `magic-docs`,
  `jack-guide` all present, so items 5, 6, 9 and 10 ship.
- `jack skills` → `run` (L14), `simplify` (L16), `init` (L8) and `review` (L13, description carrying
  both the effort levels and `--fix`) all `source: built-in`, so items 1–4 ship; `ci-watch` (L5)
  built-in, so item 7 ships.
- `no-local-builds` appeared at L56 — under `source`, **not** `built-in`. That distinction is the
  whole finding: installed on this operator's machine, absent from the product.

Two P2 items also do not appear as skills: `loop` and `schedule`. Their *capability* ships as the
`Schedule` tool and the `/schedules` command, so they are an ergonomics gap rather than a missing
feature, and they were left for their own issue rather than folded in here.

## What is deliberately not in this change

The deny itself. `no_local_build.rs` already exists and already refuses; re-implementing it would
have been the obvious wrong move from the issue title ("deny build verbs in the tool layer"), and the
audit is what showed the tool layer was the half already done.
