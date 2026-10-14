# Spec: the `/status` panel (the three-tab diagnostics surface)

**Area:** `area::tui` · **Issue:** #134 (slash dispatch)
**Status:** M-observation — **PARTIAL**: the panel's *content* is observed; a full cell-exact grid
was not retained (see §4).
**Reference under test:** `claude-local` @ `77c0428` (`dist/cli.mjs`, run interactively)
**Oracle:** the phase-1 PTY enumeration (pyte grids, 120×40), output `ref_enum2.out` §`slash-status`.

> Clean-room reference material. Every claim is an **observation** of the running binary; no
> reference source was read.

---

## 1. What `/status` renders (observed)

Typing `/status` and pressing Enter replaces the composer area with a **tabbed panel**. The tab row
and the **Status** tab's fields were captured verbatim:

```
   Status   Config   Usage
  Version: 1.0.0-local+g77c04285d.dirty.20261005
  Session name: /rename to add a name
  Session ID: 1ae8c3ed-3cfb-4f38-929e-8fed83771ecd
  cwd: /tmp/tuiparity-cwd
  Auth token: ANTHROPIC_AUTH_TOKEN
  Anthropic base URL: http://127.0.0.1:9
  Model: nvidia/DeepSeek-V4.1-Flash-NVFP4
  MCP servers: 1 connected, 2 pending · /mcp
  Setting sources: User settings
  Esc to cancel
```

Structure: a **three-tab header** (`Status` / `Config` / `Usage`), a set of `Label: value` rows,
and a footer `Esc to cancel`. Several values are **live wiring** the operator would use to confirm a
config took effect (`Anthropic base URL`, `Model`, `Auth token`, `Setting sources`, `MCP servers`),
and two are **affordances** — `Session name: /rename to add a name` names the command to set it, and
`MCP servers: … · /mcp` names the command to open the manager.

## 2. The panel is a tab set, not a list
The header lists **three** views. Only **`Status`** was captured rendering its fields; **`Config`**
and **`Usage`** — and the key that switches tabs — were **not reached**. Recorded, not filled in.

## 3. `/help` and `/config` rendered NO panel (observed — the empty states)
In the same phase-1 run, `/help` (twice) and `/config` (Enter) left the screen at the **rest state**
(`❯`, `? for shortcuts`) — **no panel content appeared in any retained frame**. So for those two,
the panel state was **not reached**; this is recorded as INCONCLUSIVE, not as "the commands do
nothing". (The sweep's `20261014-06-slash-help` is the same INCONCLUSIVE — a second, later run that
also did not reach `/help`'s output.)

## 4. Why this is PARTIAL (honest limitation)
The `/status` capture is a **partial grid** (the panel rows quoted above), not a full 120×40
cell-exact frame: the retained enumeration output printed the panel region, not the whole screen.
A faithful **cell-exact fixture therefore does not exist** for `/status`, and it **cannot be re-taken
right now** — reference launches are suspended (a launch was observed to activate the operator's
`appium-mcp-backend` build). The panel's *content* above is real and quoted verbatim; the *layout*
(column widths, exact row/column placement) is **not** pinned by a full frame.

## 5. Jack design (NOT an observation — stated separately)
Whether Jack ships a `/status` panel, and which of these rows it shows, is a **product call** —
**AWAITING OPERATOR**, and it is on the same footing as the day-one command set in
`docs/spec/tui/slash-commands.md` §6. This page is only the observation of what the reference shows.

## 6. Non-coverage
Does not establish the `Config`/`Usage` tabs, the tab-switch key, the panel's exact layout, or the
behaviour of `/help` and `/config` (their panel state was never reached, §3).
