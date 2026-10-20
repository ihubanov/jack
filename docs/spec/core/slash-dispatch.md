# Spec: S9 — slash-command dispatch (`/quit`, `/help`, `/clear`, `/model`)

**Area:** `area::core` · **Issue:** #171 · **Milestone:** Surface parity (#155, S9)
**Status:** M-observation (dispatch contract pinned; per-command limits declared in §2)
**Observed build:** the CLI @ `1.0.0-local+ge737d8bf8.20261020` (the banner each capture carries;
`dist/cli.mjs` mtime `2026-10-20 14:07:47 +0300`) — **NOT the held pin `77c04285d`**. Build-uncertain,
recorded rather than reconciled; no pin is advanced by this page.
**Oracles:** (a) the non-interactive entrypoint `node dist/cli.mjs` — the §3 sweep oracle
(`docs/spec/core/observation-sweep-noninteractive.md`); (b) the PTY harness
`conformance/tools/capture_tui.py` (pyte, 120×40), driven with `--permission-mode default`.
**Clean-room:** every claim below is an execution of the running CLI. No source was read.

> **Scope.** DISPATCH only: what a leading `/name` means, where it resolves, what happens when it does
> not, and which surface (interactive vs `-p`) owns which resolver. The four commands' panels are
> catalogued for their dispatch-relevant shape, with unobserved behaviour named, not inferred.
> **Plugin-supplied commands are out of scope** (Plugins milestone, #158–#161).

---

## 1. The dispatch contract (observed)

### 1.1 Interactive: `/` opens a menu, Enter dispatches the highlighted entry

Typing `/` in the empty composer opens a filtering command menu below it; typing more narrows the
list (the match is against the command's **name and/or description**, not a name prefix). **Enter
dispatches** the highlighted entry locally — e.g. Enter on `/mcp` opened the MCP-server manager; the
text was not sent to the model.

**Observation:** `tui/slash-commands.md` §1–§3; fixtures `tui/pty/20261014-05-slash-menu.txt`,
`…-05-slash-filter-m.txt`, `…-05-slash-select-first.txt`.

### 1.2 Unknown names are rejected locally, never sent to the model

`/zzz` + Enter prints `❯ Unknown skill: zzz` on the transcript line and returns to the composer. A
doubled slash (`//zzz`) is the escape for a literal leading slash and **is** sent to the model.

**Observation:** `tui/slash-commands.md` §5.2; fixture `tui/pty/20261014-08-slash-unknown-skill.txt`.

### 1.3 Non-interactive: built-ins do not exist — `/name` is a SKILL lookup only

The `-p` surface has **no built-in commands**. Each of the five S9-adjacent names resolves as a
skill, fails, and ends the turn with `result: "Unknown skill: <name>"`, `num_turns: 1`,
`duration_api_ms: 0`, **exit 0**, and **no model request**:

| input | result | exit |
|---|---|---|
| `-p "/help"` | `Unknown skill: help` | 0 |
| `-p "/model"` | `Unknown skill: model` | 0 |
| `-p "/clear"` | `Unknown skill: clear` | 0 |
| `-p "/exit"` | `Unknown skill: exit` | 0 |
| `-p "/quit"` | `Unknown skill: quit` | 0 |

A bare `-p "/"` prints ``Commands are in the form `/command [args]` `` (exit 0). A leading `/name`
that **does** resolve to a skill expands a `<command-message>` block into the turn before it is sent
(observed for `/orchestrate`).

**Contract (architect-confirmed):** dispatch rule is interactive = built-in table ∪ skills;
`-p` = skills only. Core implements a `-p` built-in name through the same `Unknown skill: <name>`
result path as any unresolved skill — no separate built-in rejection path.

**Observation:** `conformance/fixtures/core/171-slash-dispatch-noninteractive.json` (this page's five
runs); `docs/spec/core/observation-sweep-noninteractive.md` §2.4; `docs/spec/agents/bundled-commands.md`
§2.1, §4 (skill expansion).

### 1.4 `--disable-slash-commands` empties the skill registry (non-interactive)

Help text: `Disable all skills`. Observed non-interactively: a **real, listed skill** invoked as
`-p "/update-config"` resolves without the flag; with `--disable-slash-commands` it becomes
`Unknown skill: update-config`. So the flag empties the **skill registry**.

**Not observed:** whether the interactive **built-ins** (`/help`, `/model`, `/clear`, `/exit`) are
also disabled, and what the interactive surface renders for a disabled name. The flag's own help
wording says "skills", and only the skill half is measured. **Do not infer the built-in half.**

**Jack's built-in half is a design choice, not parity:** Jack disables built-ins as well, per the
flag's plain reading — *inferred from the flag name, not observed*. This is declared non-coverage
against the reference and must not be presented as reference behaviour.

**Observation:** `docs/spec/core/observation-sweep-noninteractive.md` §#171.

---

## 2. The four commands (dispatch-relevant observation, with limits)

Each row is one PTY run of the observed CLI: type `/name`, then exactly **one** Enter. In all four
runs the panel appears and persists with **no model turn observed** (no spinner, no transcript
growth); the dispatch is local.

### 2.1 `/help` — a tabbed help panel

```
❯ /help
  Claude Code v1.0.0-local+…  general   commands   custom-commands
  Claude understands your codebase, makes edits with your permission, and executes commands — right from your terminal.
  Shortcuts
  ! for bash mode           double tap esc to clear input        ctrl + shift + - to undo
  / for commands            shift + tab to auto-accept edits     ctrl + z to suspend
  @ for file paths          ctrl + o for verbose output          ctrl + v to paste images
  & for background          ctrl + t to toggle tasks             meta + p to switch model
  /btw for side question    backslash (\) + return (⏎) for       meta + o to toggle fast mode
                            newline                              ctrl + s to stash prompt
                                                                 ctrl + g to edit in $EDITOR
  For more help: https://code.claude.com/docs/en/overview
  Esc to cancel
```

Three tabs: **`general`** (shown), **`commands`**, **`custom-commands`**. The panel is a keyboard
**shortcut** reference, not a command list; it itself declares `/ for commands`.

**Observation:** fixture `tui/pty/20261020-01-slash-help.txt`.

**Non-coverage:** the `commands` and `custom-commands` tabs (never selected), the panel's navigation
keys, whether it scrolls, and the effect of the advertised `Esc to cancel` (Esc was not pressed).

### 2.2 `/model` — a model picker

```
❯ /model
  Select model
  Switch between Claude models. Applies to this session and future Claude Code sessions.
  For other/previous model names, specify with --model.
    1. Default (recommended)     Use the default model (currently <model>)
    2. <endpoint model>          Endpoint model · <endpoint>
  ❯ 3. <current model> ✔        Endpoint model · <endpoint>
    4. <endpoint model>          Endpoint model · <endpoint>
  ● High effort (default) ← → to adjust
  Use /fast to turn on Fast mode (Opus 4.6 only).
  Enter to confirm · Esc to exit
```

The picker is **local and modal**: the composer keeps `❯ /model`, the list is numbered with a `❯`
selection marker and `✔` on the current entry, and the footer advertises `Enter to confirm ·
Esc to exit`. Model names and endpoints are the installed build's own config — they are **content,
not contract**.

**Observation:** fixture `tui/pty/20261020-02-slash-model.txt` (internal endpoint scrubbed to
`<endpoint>`, model names in the fixture are the observed build's).

**Non-coverage:** confirming a selection, what is persisted and where ("future sessions" is the
panel's claim, not an observation), the `← →` effort adjustment, `Esc` to exit, and the meaning of
the `/fast` hint.

### 2.3 `/clear` — echoes the command, resets the composer

At rest, `/clear` + Enter renders the command line and a collapsed result line:

```
❯ /clear
  ⎿  (no content)
  ────────
❯
```

The composer is empty and focused afterwards; no model turn runs.

**Observation:** fixture `tui/pty/20261020-03-slash-clear.txt`.

**Non-coverage:** the capture began with **no prior transcript**, so "clears existing turns" is
**not observed** — only that dispatch is local and the composer is reset. Whether session state
(history file, model context) is also reset is unobserved.

### 2.4 `/quit` is **not** the observed command name — it is `/exit` (displayed `(quit)`)

Typing `/quit` does **not** list a command named quit. The menu's top entry is:

```
❯ /quit
  /exit (quit)      Exit the REPL
  …fuzzy matches (/web-driving, /update-config, /orchestrate, …)
```

Typing `/exit` lists `/exit — Exit the REPL` as an exact-name match. So the observed CLI's
command is **`/exit`**, and the label `(quit)` is a displayed alias; `/quit` is a substring match on
that label, not a command. `-p "/quit"` and `-p "/exit"` both fail as `Unknown skill` (§1.3).

**Architect ruling (2026-10-20) — Jack accepts `/quit` as an alias by design.** The page states it in
exactly this shape, and it is **not** in the observed column:

> `/quit` is displayed by the reference as an alias (`/exit (quit) — Exit the REPL`) but `quit` as
> accepted INPUT is NOT observed — it is a substring match on the label. Jack accepts it as an alias
> by design.

**Observation:** fixtures `tui/pty/20261020-04-slash-quit-not-a-command.txt`,
`tui/pty/20261020-05-slash-exit-menu.txt`.

**Not observed — the exit transition.** Under the harness's single-Enter protocol the process did
**not** terminate for either spelling within the capture window (the panel stayed open). This matches
the earlier `Ctrl-C` captures, which were likewise INCONCLUSIVE. The exit code, terminal restore, and
any "session saved" notice are **not pinned**. (An appended `u` in a later grid line is a PTY
rendering artifact seen for both names; the fixtures use the clean pre-Enter frame and do not
interpret it.)

---

## 3. What Jack must implement (dispatch half — the #171 contract)

1. **One resolver, two surfaces.** Interactive: resolve `/name` against the **built-in command
   table ∪ loaded skills**. Non-interactive (`-p`): resolve against the **skill registry only** —
   built-in names are `Unknown skill`, exit 0, no model request (§1.3).
2. **Dispatch is local and happens before any provider call.** A resolved built-in runs its local
   action; a resolved skill expands into the turn; an unresolved name produces
   `Unknown skill: <name>` and **never** a model request (§1.2, §1.3).
3. **A doubled leading slash is literal.** `//text` is a model-bound message; it is not a command
   lookup (§1.2).
4. **Bare `/`** in `-p` prints the usage line; interactively it opens the menu (§1.1, §1.3).
5. **`--disable-slash-commands` empties the skill registry.** Jack also disables built-ins — a Jack
   design choice *inferred from the flag name, not observed* (§1.4). The built-in half is declared
   non-coverage against the reference.
6. **Name spelling:** implement `/exit` as the exact command and accept `/quit` as an alias — an
   architect-ruled Jack choice, not an observation (§2.4, §5).

**Out of scope:** the plugin-supplied command surface (#158–#161); the TUI's menu rendering,
keybindings, and picker widgets (jack-tui); the day-one command **set** (a product call — the TUI page
carries it as AWAITING OPERATOR, `tui/slash-commands.md` §6).

---

## 4. Non-coverage (explicit)

- Plugin/marketplace commands — another milestone, not a gap here.
- `/help` tabs other than `general`; panel navigation and Esc.
- `/model` confirm/persist, `← →` effort, Esc; model list contents (config, not contract).
- `/clear` over a non-empty transcript; any history-file or context reset.
- `/exit`/`/quit` exit transition (code, terminal restore, notices).
- `--disable-slash-commands` interactively, and its effect on built-ins.
- Menu arrow-key navigation (still unobserved — `tui/slash-commands.md` §5.3).

---

## 5. Architect rulings (2026-10-20)

1. **Alias spelling — APPROVED.** Implement `/exit` as the exact command and accept `/quit` as an
   alias. The acceptance of `quit` as input is **not** observed; it is a Jack design choice (§2.4).
2. **Flag scope — built-ins are disabled too.** Skills are the observed half; disabling built-ins is a
   Jack design choice *inferred from the flag name, not observed*, and is declared non-coverage, not
   reference parity (§1.4).
3. **Exit transition — stays INCONCLUSIVE.** One Enter not terminating the process is a declared
   limit of the harness protocol, the same class as the earlier `Ctrl-C` rows. No transition
   semantics are inferred (§2.4).

## 6. Fixtures and provenance

- `conformance/fixtures/tui/pty/20261020-0{1..5}-slash-*.txt` — the five PTY grids above (host paths
  scrubbed to `<repo>`, endpoint to `<endpoint>`; vintage in each banner).
- `conformance/fixtures/core/171-slash-dispatch-noninteractive.json` — the five `-p` results.
- `docs/provenance/core/171-slash-dispatch.md` — one row per observation.
