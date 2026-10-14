# `fixtures/tui/pty` — reference TUI captures (payloads)

Cell-exact **pyte** grids (120×40) of the **running reference**, captured by driving it under a
pseudo-terminal. Like the other payloads here, they are **evidence, not replayed cases** (the
conformance runner's kinds are `cli`/`cli-cases`/`http`/`socket`/`tool`; a pty grid is none of
them). They live here because this is the conformance suite's pty surface.

**Every cell line is shown verbatim as the reference drew it. Paths in the host were scrubbed
(`<home>`, `<repo>`) — nothing else was changed.**

## Capture vintages — and a discrepancy, recorded

Each of these was captured against the reference bundle the **grid header** reports:
**`1.0.0-local+gb9a9adacf.dirty.20261014`**. The capture **sidecar** (`*.meta.txt` in the sweep
output, not committed) records `bundle=1.0.0-local+g77c04285d.dirty.20261005` — that field is
**stale**: the grid is authoritative (it is the process's own banner). Recorded rather than
silently reconciled: a capture whose vintage metadata disagrees with its own header is exactly the
kind of thing a later reader would trust the wrong half of.

## The 2026-10-14 interactive sweep

| capture | what the frame SHOWS | status | reason |
|---|---|---|---|
| `20261014-01-composer-at-rest` | the idle composer: welcome box, `❯` empty, `? for shortcuts`, `● high · /effort` | **ACTIVE** | reached — this is the at-rest state |
| `20261014-02-working-after-submit` | after typing `hello world` + Enter: `❯ hello world`, `✻ Noodling…`, status `esc to interrupt` | **ACTIVE** | reached — the in-flight state, incl. the `esc to interrupt` hint |
| `20261014-03-esc-to-interrupt` | after Esc: `✻ Perusing…` with the status back to `? for shortcuts`; then `❯ hello world` with the spinner gone | **ACTIVE** | reached — the interrupt |
| `20261014-04-ctrl-c-once` | the **rest state** (`❯`, `? for shortcuts`); sidecar `exited=False` | **INCONCLUSIVE** | the frame shows **no visible Ctrl-C effect** and the process did not exit — the state this capture is named for was **not reached** |
| `20261014-04-ctrl-c-twice` | the **rest state**; sidecar `exited=False` | **INCONCLUSIVE** | same — a second Ctrl-C that neither exits nor changes the frame is **not** an observation of the exit behaviour |
| `20261014-05-slash-menu` | typing `/` opens a **filtering command menu** below the composer (`❯ /` then `/peers`, `/update-config`, `/init`, `/takeover`, `/ntfy-notify`, `/add-dir`, …) | **ACTIVE** | reached |
| `20261014-05-slash-filter-m` | typing `/m` **narrows** the menu (`/mcp`, `/model`, `/memory`, `/mobile`, `/plugin (marketplace)`, `/peers`) | **ACTIVE** | reached |
| `20261014-05-slash-select-first` | Enter on the highlighted item **dispatched it** (the MCP-server manager: `User MCPs`, `Agent MCPs`, `Built-in MCPs`, `↑↓ to navigate · Enter to confirm · Esc to cancel`) | **ACTIVE** | reached — the dispatch |
| `20261014-06-slash-help` | the **rest state** (`❯` empty, `? for shortcuts`) | **INCONCLUSIVE** | the frame shows **none of `/help`'s output** — the help state was **not reached**; kept INCONCLUSIVE, **not** promoted to MISSING |
| **`2026-10-14-write-permission-dialog`** | *(no capture)* | **INCONCLUSIVE** | the Write permission dialog needs a live gateway turn that produces a Write tool call; the sweep did not reach it. Kept INCONCLUSIVE with this reason — it is the **tenth** row, not a MISSING one |

**Not covered by any of these:** Escape **on the slash menu**, and an **unknown command** — no
frame reached either. Recorded in the spec (`docs/spec/tui/slash-commands.md` §5), not filled in.
