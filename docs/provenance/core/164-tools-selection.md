# Provenance — core — #164: the `--tools` acceptance contract

Observation-backed provenance for the `--tools` selection flag (#164 / #155 bucket B).

**Scope of this MR: none of the rows below are new executions.** They are the 2026-10-14
non-interactive sweep rows, re-stated against the spec page so the observed contract has a
provenance anchor. No probe was launched for this change; the sweep
(`docs/spec/core/observation-sweep-noninteractive.md` §#164) and the pinned help capture are the
observations. Fork vintage, scratch `CLAUDE_CONFIG_DIR`, plugins/MCP off, one launch at a time and
probe interlock are as recorded in that sweep.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | `--tools nosuchtool -p hi` exits **0**: the value is accepted with **no validation** against the built-in set, and a turn runs | non-interactive sweep §#164: `node dist/cli.mjs --tools nosuchtool -p hi` (rc 0) | `docs/spec/tools/tool-set.md` §5, `docs/spec/core/cli-surface.md` §3 | — (sweep row; no golden fixture) |
| 2026-10-14 | The help string is exactly: `--tools <tools...>` — "Specify the list of available built-in tools from the built-in set. Use `""` to disable all tools, `default` to use all tools, or specify tool names (e.g. `Bash,Edit,Read`)." | pinned capture `conformance/fixtures/core/cli-help.txt:56` | `docs/spec/tools/tool-set.md` §5 | `conformance/fixtures/core/cli-help.txt` |

**Declared non-coverage (not observed, not inferred):**

- Whether `""` empties the `tools` array, whether `default` is a literal sentinel or a resolution
  step, and whether a named subset shrinks the array.
- How `--tools` composes with `--allowed-tools` / `--disallowed-tools` (override, intersection, or
  independence). The reference's deny-wins rule is documented for the allow/deny pair only.
- Tokenisation: the help shows a comma example, but the parameter is variadic; whether a
  comma-joined value is split is not observed.
- The flag's **implementation** state is unchanged: `--tools` still has no parser field in
  `crates/jack-cli/src/main.rs`, and the row remains declared `core-planned` in
  `conformance/surface-gaps.txt`. This MR pins the oracle; it does not land the flag.
