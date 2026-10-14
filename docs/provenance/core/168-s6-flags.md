# Provenance — core — #168 S6: `--setting-sources` / `--strict-mcp-config` / `--messaging-socket-path`

Observation-backed provenance for the S6 config/socket flag group (#168). The reference under test is
the pinned fork bundle, run **by execution only** at the entrypoint (`node dist/cli.mjs …`), vintage
`1.0.0-local+gfc2a543f4.20261014`; no reference source was read. `--setting-sources` was
**re-observed** on this run (all cases below). The `--strict-mcp-config` and `--messaging-socket-path`
rows rest on the committed sweep (`docs/spec/core/observation-sweep-noninteractive.md` §#168) and the
`--help` capture; their **live re-verification is BLOCKED** by the fleet-wide reference-launch ban in
force while this landed (see the limit note at the foot).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | `--setting-sources bogus -p hi` → **exit 1**, stdout empty, stderr exactly `Error processing --setting-sources: Invalid setting source: bogus. Valid options are: user, project, local`. The value **IS validated** against `{user, project, local}`. | ran `node dist/cli.mjs --setting-sources bogus -p hi` (scratch `CLAUDE_CONFIG_DIR`, plugins/MCP off, `CLAUDE_LOCAL_NO_AUTO_UPDATE=1`) and captured exit + both streams | `docs/spec/core/observation-sweep-noninteractive.md` §#168 | `crates/jack-cli/tests/cli.rs` |
| 2026-10-14 | A **valid** `--setting-sources` value is accepted and a turn runs: `user`, `project`, `local`, `user,project`, `user,project,local`, `user,user`, and the **empty** value `""` all → exit 0. | ran each value with `-p hi` on the live gateway; all exit 0 | §#168 | `crates/jack-cli/tests/cli.rs` |
| 2026-10-14 | The value is **greedy**: `--setting-sources -p hi` consumes `-p` as the value (not a missing-argument error), then refuses it — exit 1, `Invalid setting source: -p`. | ran `--setting-sources -p hi`; captured the `-p`-named refusal | §#168 | `crates/jack-cli/tests/cli.rs` |
| 2026-10-14 | `--strict-mcp-config` takes **NO value** (`--help`: `Only use MCP servers from --mcp-config, ignoring all other MCP configurations`); the bare flag is accepted, a turn runs. | committed sweep §#168 (`--strict-mcp-config -p hi` → exit 0) + `--help` capture | §#168, §3 | `conformance/fixtures/core/cli-help.txt` |
| 2026-10-14 | `--messaging-socket-path <path>` takes a value and does **NOT validate** it — the **asymmetry** with `--setting-sources`: a path whose directory does not exist (`/nonexistent-dir-xyz/s.sock`) is accepted, a turn runs. | committed sweep §#168 (`--messaging-socket-path … → exit 0`, "path not validated") + `--help` capture | §#168, §3 | `conformance/fixtures/core/cli-help.txt` |
| 2026-10-14 | **jack-cli implements all three (#168, surface parity S6):** all three parse and appear in `--help`; `--setting-sources` reproduces the exact refusal (`Error processing --setting-sources: Invalid setting source: <x>. Valid options are: user, project, local`, exit 1) and its greedy value (`allow_hyphen_values`); the selection gates which settings layers the config surfaces read (`--dump-config` skips an unselected layer). `--strict-mcp-config` (boolean) restricts MCP discovery to `--mcp-config` alone. `--messaging-socket-path` overrides the held session's peer inbox socket path, taken as given and **not validated**. This closes three of the CORE-25 flags (#155) and drops their three rows from `conformance/surface-gaps.txt`. | Design realization of the observed §#168 contract; `--help` presence, the refusal, the greedy value and the layer selection graded by `crates/jack-cli/tests/cli.rs`; the declared-ledger fold by `ops/surface-coverage-gate.sh` | §#168 | `crates/jack-cli/tests/cli.rs` |

**Limit / non-coverage.** `--setting-sources` was re-observed live this session. `--strict-mcp-config`
and `--messaging-socket-path` were **NOT** re-observed live — their precise behavior was to be
re-verified when a fleet-wide reference-launch ban halted all further local reference executions mid-
#168. Their rows rest on the committed sweep observation plus the `--help` capture; the deeper
semantics Jack implements (the MCP gate; the socket-path override) are Jack-internal realizations of
the captured help text, **BLOCKED for live re-verification** until the ban lifts. The one unobserved
`--setting-sources` detail — the exact effect of a **padded** list element (`"user, project"`) — is
left strict (no trimming): the raw token is named in the refusal.
