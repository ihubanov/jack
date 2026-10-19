# Spec: Slash-command dispatch (the `/` menu)

**Area:** `area::tui` · **Issue:** #134 (the slash-dispatch gap) · **Status:** M-observation
**Observed build:** the CLI @ `77c0428` (`dist/cli.mjs`, run interactively)
**Oracle:** the PTY harness `conformance/tools/capture_tui.py` (pyte cell-exact grids, 120×40).
Fixtures: `conformance/fixtures/tui/pty/20261014-05-slash-*.txt`, `…-06-slash-help.txt`.

> Clean-room reference material. Every claim is an **observation** of the running binary; no
> reference source was read. This is the surface the operator hits in his **first minute** — he
> types `/effort` and `/help`.

---

## 1. How the menu opens (observed)

Typing **`/`** in the empty composer opens a **filtering command menu directly below the composer
line**. The composer still shows what was typed (`❯ /`), and the menu lists commands as
`<name>` + a short description:

```
❯ /
  /peers               Talk to the user's other Claude Code sessions: list them, message one, …
  /update-config       Use this skill to configure the Claude Code harness via settings.json. …
  /init                Initialize a new CLAUDE.md file with codebase documentation
  /takeover            Import official Claude Code project config (agents, sub-agents, skills, …)
  /ntfy-notify         Send a push notification to the user's Android via their self-hosted ntfy …
  /add-dir             Add a new working directory
```

**Observation:** fixture `tui/pty/20261014-05-slash-menu.txt`.

## 2. What filtering does to the list (observed)

Typing more characters **narrows the list to entries that match the typed text**. With `/m`:

```
❯ /m
  /mcp                                            Manage MCP servers
  /model                                          Set the AI model for Claude Code (currently …)
  /memory                                         Edit Claude memory files
  /mobile                                         Show QR code to download the Claude mobile app
  /plugin (marketplace)                           Manage Claude Code plugins
  /peers                                          Talk to the user's other Claude Code sessions: …
```

The match is **not a strict prefix of the name**: `/plugin (marketplace)` and `/peers` survive `/m`
— their **name text** (`marketplace`) or their **description** (`message o…`) contains the letters.
So the filter matches the **typed text against the command's name and/or description**.

**Observation:** fixture `tui/pty/20261014-05-slash-filter-m.txt`.

## 3. What Enter does (observed)

**Enter dispatches the highlighted command.** With `/m` filtered and the first item (`/mcp`)
highlighted, Enter opened the **MCP-server manager** — the command ran, it was not sent to the model:

```
    User MCPs (<home>/.claude-local/.claude.json)
  ❯ appium-mcp · ◯ connecting…
    claude-code-explorer · ✔ connected
    Agent MCPs … / Built-in MCPs …
  ↑↓ to navigate · Enter to confirm · Esc to cancel
```

**Observation:** fixture `tui/pty/20261014-05-slash-select-first.txt`.

## 4. The status-line surface (observed)

`/effort` is **surfaced in the status line**, right of the shortcut hint, on every frame:
`● high · /effort`. That is the observed CLI advertising a slash command as the way to change the
value next to it.

**Observation:** every `20261014-0*-*.txt` frame; e.g. `20261014-01-composer-at-rest.txt`.

## 5. Escape, and an unknown command (observed — follow-up captures)

Originally recorded here as unestablished; two follow-up reference runs closed them.

### 5.1 Escape dismisses the menu
**Escape closes the menu and leaves the typed text in the composer** — after `/` then Esc, the
composer still reads `❯ /` and the menu is gone (the status row drops the menu, keeping `● high ·
/effort`). Esc is a **dismiss**, not a clear.

**Observation:** fixture `tui/pty/20261014-07-slash-esc-closes-menu.txt`.

### 5.2 An unknown command is REJECTED locally — `Unknown skill: <name>`
`/zzz` then Enter prints, on the transcript line:

```
❯ Unknown skill: zzz
```

and returns to the composer (`? for shortcuts`) — it **does not exit** and is **not sent to the
model**. So the observed CLI does **not** treat an unmatched `/name` as text. (Contrast: a **`//zzz`**
— a doubled slash — *is* sent to the model as a turn; the observed CLI uses `//` as the escape for a
literal leading slash. Both observed.)

**Observation:** fixture `tui/pty/20261014-08-slash-unknown-skill.txt` (the `/zzz` frames; the
`//zzz`-to-model behaviour is noted from the same run, not separately pinned).

### 5.3 Still not established
- **Arrow-key navigation of the command menu** — the MCP picker (§3) shows `↑↓ to navigate`; the
  command menu's own navigation keys are not visible in the captures.
- The exact **exit/timeout** semantics of the `/zzz` rejection message.

## 6. The commands Jack must have on day one

The bar is the operator's first minute and a **capture-backed** reason, never taste:

| command | why it is on the list | evidence |
|---|---|---|
| **`/help`** | the operator's own stated first-minute command | operator; **no capture yet** — §5 |
| **`/effort`** | the operator's own; and the observed CLI **surfaces it in the status line** beside the value it changes | §4 (`20261014-01-…`) |

**Nothing else is on the list.** The observed CLI's menu *lists* many commands (`/init`, `/mcp`,
`/model`, `/memory`, `/mobile`, `/plugin`, `/peers`, `/add-dir`, `/takeover`, `/ntfy-notify`,
`/update-config`) — but **listing a command is not a reason Jack must have it on day one.** Each
would need a capture showing it is needed, and none is cited here. Adding one is a **product call**:

> **AWAITING OPERATOR** — whether any command beyond `/help` and `/effort` belongs on the day-one
> list. (Some are plainly Jack's own to decide, e.g. whether Jack ships an `/mcp` picker at all.)

**AWAITING OPERATOR** — the day-one **set** itself, since it is the operator's product call.

---

## 7. Non-coverage
Observes how the menu **opens**, **filters**, and **dispatches on Enter**, and that `/effort` is a
status-line surface. It does **not** establish Escape, unknown-command handling, or menu navigation
(§5); it does **not** implement the TUI side (jack-tui's #200/#190); and it does **not** decide the
day-one command set (§6, AWAITING OPERATOR).
