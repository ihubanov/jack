# conformance/fixtures/tui

Golden captures for the TUI/renderer surface — issue **#20**
(`docs/spec/tui/stream-json.md`).

| Payload | Manifest | What it is |
|---|---|---|
| `stream-json.jsonl` | `stream-json.meta.json` | `--print --verbose --bare --output-format stream-json` on a trivial prompt → 3 JSONL lines (`system/init` → `assistant` → `result/success`) |
| `stream-json-session-hooks.jsonl` | `stream-json-session-hooks.meta.json` | Same command, no `--bare`, SessionStart hooks active → 9 lines (adds 3 `hook_started` + 3 `hook_response` before `init`) |
| `stream-json-requires-verbose.txt` | `stream-json-requires-verbose.meta.json` | The byte-exact stderr when `--verbose` is omitted |
| `workspace-trust-record.json` | — | The **workspace-trust on-disk record** (register row **H-08S**, #202): `<config-home>/.claude.json` → `projects["<abs cwd>"].hasTrustDialogAccepted`, its distribution (31 trusted / 29 untrusted of 60), the `-p` non-persistence negative, and the inconclusive `-p` hook/deny capability probes. See `docs/spec/tui/workspace-trust.md` §4–§5 |
| `capture-160x40/` | each capture's `manifest.json` | The **#295 160×40 before/after capture chain**: normalised PTY grids of Jack's TUI per script step, taken by `tui_parity_gate.py --record --cols 160 --rows 40`. Separate from `parity/` (the 120×40 oracle, untouched). See `capture-160x40/README.md` |

## How they were captured

The oracle is the sanctioned probe (`tasks/probe-reference.sh`), which **executes** the pinned
reference (`run.sh` → the CLI). One capture per invocation — **concurrent invocations collide**
(the launcher prints `[claude-local] waiting for another launch's update/build to finish…` and
the later one can fail). The `--verbose` diagnostic was captured by executing the entrypoint
(`node dist/cli.mjs …`) directly, because the launcher suppresses the CLI's stderr.

Captured against `claude-local` @ `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`
(version `1.0.0-local+g77c04285d.20261004`).

## Status

All three cases are **`pending`**: Jack does not emit `--output-format stream-json` yet, and the
coupling rule is not enforced in the #16 clap skeleton. The captures are the grading target for
the M1+ parity work. Interactive-mode rendering is **not reproduced** — it needs a PTY capture
harness (spec §7).
