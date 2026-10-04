# Provenance — tui

Observation-backed provenance for the **tui** area (spec: `docs/spec/tui/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | `--output-format stream-json` requires `--print` **and** `--verbose`; omitting `--verbose` prints `Error: When using --print, --output-format=stream-json requires --verbose` on stderr, empty stdout, **exit 1** (via the launcher the diagnostic is invisible — stderr suppressed — but the exit is still 1) | ran the entrypoint directly (stdin closed) for the diagnostic + exit code; ran `probe-reference.sh` with/without `--verbose` for the launcher behaviour | `docs/spec/tui/stream-json.md` §1 | `tui/stream-json-requires-verbose.txt`, `tui/stream-json.meta.json` |
| 2026-10-04 | stream-json framing = JSON Lines (one object per line, no array); event vocabulary `system`(`init`/`hook_started`/`hook_response`) → `assistant` → `result`(`success`); key shapes of `init`/`assistant`/`result` | `probe-reference.sh --print --verbose [--bare] --output-format stream-json "…"` (stdout), one invocation at a time | `docs/spec/tui/stream-json.md` §2–§4 | `tui/stream-json.jsonl` |
| 2026-10-04 | stream-json **prelude is configuration-dependent**: SessionStart hooks add 3 `system/hook_started` + 3 `system/hook_response` before `init`; the stable tail is `assistant → result/success` | same command with vs without `--bare` (hooks active) | `docs/spec/tui/stream-json.md` §5 | `tui/stream-json-session-hooks.jsonl` |
| 2026-10-04 | Interactive (no `-p`) TUI rendering — stream render, diffs, permission dialogs, status line, keybindings — **not reproduced**: renders to a TTY; no frame output observable without a terminal | ran the reference with no args; no attachable frame stream without a PTY harness | `docs/spec/tui/stream-json.md` §7 | — |
