# conformance/fixtures/core

Golden CLI-surface fixtures for issue **#1** (`docs/spec/core/cli-surface.md`).

## What's here

| File | What it is |
|---|---|
| `cli-help.txt` | Byte-exact `--help` stdout of the reference entrypoint |
| `cli-version.txt` | Byte-exact `--version` stdout |
| `cli-subcommands-help.txt` | `<command> --help` for each subcommand, delimited by `===== <cmd> --help =====` |
| `cli-subsubcommands-help.txt` | `<command> <sub> --help` for each sub-subcommand (mcp/plugin/plugin marketplace/auth), delimited by `===== <cmd> <sub> --help =====` |
| `cli-exit-codes.json` | Every parser-surface case: argv, exit code, stdout (or file ref), stderr |

## How they were captured

The oracle is the reference CLI **entrypoint executed directly**:

```
node <reference-tree>/dist/cli.mjs <args>
```

…not the `probe-reference.sh` / `run.sh` launcher, which **suppresses the CLI's stderr**
(so its diagnostics — e.g. `error: unknown option '--badflag'` — never appear). See
`docs/spec/core/cli-surface.md` §7.

Captured against `claude-local` @ commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`
(version string `1.0.0-local+g77c04285d.20261004`). The `cli-exit-codes.json` case
`unknown-subcommand` is marked `nondeterministic: true`: the first non-option token that is not
a known command is treated as a **prompt** and runs a real model turn, so its stdout is model
output and must not be byte-asserted.

## Conformance intent

Jack must reproduce these **exactly** (modulo the single `claude`→`jack` program-name
substitution in the `Usage:` banner — see the spec, §1). The `error: …` / "Allowed choices are
…" strings are observable contract, not a library requirement.
