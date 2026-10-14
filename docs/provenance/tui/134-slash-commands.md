# Provenance — tui — #134 slash-command dispatch

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | Typing **`/`** in the empty composer opens a **filtering command menu directly below the composer** — the composer keeps the typed text (`❯ /`) and the menu lists commands as `<name>` + a short description (`/peers`, `/update-config`, `/init`, `/takeover`, `/ntfy-notify`, `/add-dir`, …). | Ran the reference (`dist/cli.mjs` @ 77c0428) interactively under the PTY harness (`conformance/tools/capture_tui.py`, 120×40, pyte cell-exact) and read the grid after typing `/`. No reference source read. | `docs/spec/tui/slash-commands.md` §1 | `conformance/fixtures/tui/pty/20261014-05-slash-menu.txt` |
| 2026-10-14 | Typing more characters **narrows the menu** to entries matching the typed text against the command's **name and/or description** (with `/m`: `/mcp` `/model` `/memory` `/mobile`, plus `/plugin (marketplace)` and `/peers` — which match via their name/description text, not a name prefix). | Same harness, reading the grid after typing `/m`. | `docs/spec/tui/slash-commands.md` §2 | `conformance/fixtures/tui/pty/20261014-05-slash-filter-m.txt` |
| 2026-10-14 | **Enter dispatches the highlighted command** — with `/m` filtered and `/mcp` highlighted, Enter opened the MCP-server manager (the command ran; it was not sent to the model). | Same harness, reading the grid after Enter on the highlighted item. | `docs/spec/tui/slash-commands.md` §3 | `conformance/fixtures/tui/pty/20261014-05-slash-select-first.txt` |
| 2026-10-14 | **`/effort` is surfaced in the status line** beside the value it changes, on every frame: `● high · /effort`. | Same harness; read from the status row of any captured frame. | `docs/spec/tui/slash-commands.md` §4 | `conformance/fixtures/tui/pty/20261014-01-composer-at-rest.txt` |
| 2026-10-14 | **Escape dismisses the menu and leaves the typed text** in the composer — after `/` then Esc, the composer still reads `❯ /` and the menu is gone (a dismiss, not a clear). | Follow-up reference run under a PTY (pyte grid), reading the grid after Esc on the open menu; captured cell-exact. | `docs/spec/tui/slash-commands.md` §5.1 | `conformance/fixtures/tui/pty/20261014-07-slash-esc-closes-menu.txt` |
| 2026-10-14 | **An unknown command is rejected LOCALLY** — `/zzz` then Enter prints `❯ Unknown skill: zzz` and returns to the composer; it does **not** exit and is **not** sent to the model. (A doubled **`//zzz`** *is* sent to the model — the escape for a literal leading slash.) | Same follow-up run; read the grid after `/zzz` then Enter. | `docs/spec/tui/slash-commands.md` §5.2 | `conformance/fixtures/tui/pty/20261014-08-slash-unknown-skill.txt` |

**Not established (recorded, not filled in):** the command menu's **own** arrow-key navigation (the
MCP picker shows `↑↓ to navigate`; the command menu's keys are not visible), and the exact
timeout/exit semantics of the `/zzz` rejection (`docs/spec/tui/slash-commands.md` §5.3).

**Jack design is NOT a row here.** The day-one command list (`/help`, `/effort`) and its
**AWAITING OPERATOR** flag are in the spec §6, separated from this observation axis.
