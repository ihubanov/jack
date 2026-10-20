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

## The 2026-10-14 first-run ONBOARDING (a SECOND vintage — recorded, not reconciled)

These were captured later the same day, and their **grid header reads a different bundle**:
**`1.0.0-local+gfc2a543f4.20261014`** — not the `gb9a9adacf` the table above names. The reference on
disk was **rebuilt mid-sweep**; the header is authoritative, so the vintage is recorded as observed,
not smoothed to match. The flow was captured from a **scratch `$HOME` + scratch `$CLAUDE_CONFIG_DIR`**
(both empty, so onboarding is shown from scratch) and the launch was **network-isolated**
(`unshare -rn`) — which is load-bearing: the same launch WITHOUT isolation was observed to
`git clone https://github.com/ihubanov/hunch.git` + pip-install into `$HOME` (a session-start
provision; see the provenance fragment).

| capture | what the frame SHOWS | status |
|---|---|---|
| `20261014-09-onboarding-theme` | the **theme picker** (`Let's get started.` / `Choose the text style…` / `❯ 1. Dark mode ✔` … `6. Light mode (ANSI colors only)`) | **ACTIVE** |
| `20261014-10-onboarding-security-notes` | the **security-notes** screen: `Security notes: 1. Claude can make mistakes… 2. Due to prompt injection risks… Press Enter to continue…` | **ACTIVE** |
| `20261014-11-onboarding-workspace-trust` | the **workspace-trust** dialog (same shape as `workspace-trust.txt`, here with the scratch path) | **ACTIVE** |

**Order observed (Enter at each prompt): theme picker → security notes → workspace-trust →
composer.** Every frame carries a startup line `Unhandled promise rejection …
resourceFromAttributes is not a function` — a **genuine startup error in this vintage**, shown
verbatim (only host paths scrubbed to `<bundle>`), not hidden.

**The seed — `onboarding-seed.json`.** The config file the reference **itself wrote** as the flow
completed. The load-bearing keys are `hasCompletedOnboarding: true` and
`projects.<workspace>.hasTrustDialogAccepted: true`; the exact minimal subset was **not** tested
(only the full file was observed), so the file records the observation and names the two keys as the
gates, rather than asserting an untested two-key minimum.

## The 2026-10-20 S9 slash-command dispatch (a THIRD vintage)

Captured for #171 (`docs/spec/core/slash-dispatch.md`). Every grid header reads
**`1.0.0-local+ge737d8bf8.20261020`** — a newer, **build-uncertain** bundle than the two vintages
above and **not** the held pin; recorded as observed, no pin advanced.

| capture | what the frame SHOWS | status |
|---|---|---|
| `20261020-01-slash-help` | `/help` + Enter → the **tabbed help panel**: `general` (shown; a keyboard-shortcut grid + docs link + `Esc to cancel`), `commands`, `custom-commands` | **ACTIVE** — supersedes the 2026-10-14 `06-slash-help` INCONCLUSIVE (whose reason was harness readiness, below) |
| `20261020-02-slash-model` | `/model` + Enter → the **model picker** (`Select model`; numbered list with `❯ … ✔`; effort row `← → to adjust`; `Enter to confirm · Esc to exit`) | **ACTIVE** — internal endpoint scrubbed to `<endpoint>` |
| `20261020-03-slash-clear` | `/clear` + Enter → `❯ /clear` + `⎿ (no content)`; composer reset | **ACTIVE** — at rest; clearing a non-empty transcript NOT observed |
| `20261020-04-slash-quit-not-a-command` | `/quit` → **no `quit` command**; the menu's top entry is `/exit (quit) — Exit the REPL` | **ACTIVE** — the finding: the command is `/exit`, `(quit)` is its displayed label |
| `20261020-05-slash-exit-menu` | `/exit` → exact-name menu entry `/exit — Exit the REPL` | **ACTIVE** (dispatch); the **exit transition is NOT observed** — one Enter did not terminate the process, matching the INCONCLUSIVE Ctrl-C rows above |

**Readiness sentinel (the 2026-10-14 `06-slash-help` reason).** `capture_tui.py` types only after it
sees `? for shortcuts` (or `? for help`) on the status line. Under this vintage's default
**`bypass permissions on`** banner that hint is absent, so input never reaches the composer and the
capture is a false "nothing happened". These runs pass **`--permission-mode default`**, where the
hint is present. The harness was not changed; the launch mode was.

**Scrubbing.** Host paths → `<repo>`; the internal model endpoint → `<endpoint>`. Model names are the
observed build's config and are left verbatim (content, not contract). Two later grids for `/quit`
and `/exit` gained a stray `u` after Enter (a PTY rendering artifact, not app state); the committed
fixtures use the clean pre-Enter frame and do not interpret it.
