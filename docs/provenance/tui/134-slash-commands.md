# Provenance — tui — #134 slash-command dispatch

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | Typing **`/`** in the empty composer opens a **filtering command menu directly below the composer** — the composer keeps the typed text (`❯ /`) and the menu lists commands as `<name>` + a short description (`/peers`, `/update-config`, `/init`, `/takeover`, `/ntfy-notify`, `/add-dir`, …). | Ran the reference (`dist/cli.mjs` @ 77c0428) interactively under the PTY harness (`conformance/tools/capture_tui.py`, 120×40, pyte cell-exact) and read the grid after typing `/`. No reference source read. | `docs/spec/tui/slash-commands.md` §1 | `conformance/fixtures/tui/pty/20261014-05-slash-menu.txt` |
| 2026-10-14 | Typing more characters **narrows the menu** to entries matching the typed text against the command's **name and/or description** (with `/m`: `/mcp` `/model` `/memory` `/mobile`, plus `/plugin (marketplace)` and `/peers` — which match via their name/description text, not a name prefix). | Same harness, reading the grid after typing `/m`. | `docs/spec/tui/slash-commands.md` §2 | `conformance/fixtures/tui/pty/20261014-05-slash-filter-m.txt` |
| 2026-10-14 | **Enter dispatches the highlighted command** — with `/m` filtered and `/mcp` highlighted, Enter opened the MCP-server manager (the command ran; it was not sent to the model). | Same harness, reading the grid after Enter on the highlighted item. | `docs/spec/tui/slash-commands.md` §3 | `conformance/fixtures/tui/pty/20261014-05-slash-select-first.txt` |
| 2026-10-14 | **`/effort` is surfaced in the status line** beside the value it changes, on every frame: `● high · /effort`. | Same harness; read from the status row of any captured frame. | `docs/spec/tui/slash-commands.md` §4 | `conformance/fixtures/tui/pty/20261014-01-composer-at-rest.txt` |

**Not established (recorded, not filled in):** **Escape on the menu**, **unknown-command** handling
(`/zzz` — rejected, sent to the model, or something else), and the command menu's **own** arrow-key
navigation — no frame reached any of them (`docs/spec/tui/slash-commands.md` §5).

**Jack design is NOT a row here.** The day-one command list (`/help`, `/effort`) and its
**AWAITING OPERATOR** flag are in the spec §6, separated from this observation axis.
