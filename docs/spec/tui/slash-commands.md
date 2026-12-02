# Spec: Slash-command dispatch (the `/` menu)

**Area:** `area::tui` · **Issue:** #134 (the slash-dispatch gap) · **Status:** M-observation
**Observed build:** the CLI @ `77c0428` (`dist/cli.mjs`, run interactively)
**Oracle:** the PTY harness `conformance/tools/capture_tui.py` (pyte cell-exact grids, 120×40).
Fixtures: `conformance/fixtures/tui/pty/20261014-05-slash-*.txt`, `…-06-slash-help.txt`.

> Clean-room reference material. Every claim is an **observation** of the running binary; no
> reference source was read. This is the surface the operator hits in his **first minute** — he
> types `/effort` and `/help`.
>
> **#693** adds `/resume` and `/rename` (§6.2–§6.4). Those sections are **operator-specified**,
> not observed: the ruling and its reason are stated there, in the same form §6.1 uses for
> `/takeover`.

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

**Settled for `/resume` and `/rename` (operator ruling, #693).** Both join the list by the same
reasoning as `/takeover`: the operator asked for them *in-session*, and neither has an upstream
equivalent to capture — a picker over *Jack's own* stored sessions, and a name for the current
one, are Jack's own surfaces. The specified behaviour is §6.2–§6.4.

**Settled for `/takeover` (operator ruling 2026-11-16, #587).** `/takeover` joins the list. The
ruling is explicit — the operator wants it *in-session*, not only as the `jack takeover` subcommand —
so the reason is the operator's, not a capture. The command is Jack's own surface with no upstream
equivalent to copy, which is why it does not need a parity capture to exist: it is a new way IN to an
importer Jack already ships.

> **AWAITING OPERATOR** — the day-one **set** itself, since it is the operator's product call. This
> marker still stands for every command OTHER than `/help`, `/effort`, `/takeover`, `/resume`
> and `/rename`.

### 6.1 `/takeover` — an acting command that runs the CLI's own importer

`/takeover [args]` ACTS. It runs the shipped importer in-process and prints its output into the
transcript, so the operator need not leave the session to recon or to import. It does **not** expand
into a turn and does **not** route the work through the `session-takeover` sub-agent: an earlier
draft of this section proposed that, and it was wrong for a reason worth recording — expansion asks
the model to do what the binary can already do, costs a turn and a token budget to do it, and lets a
proxy decide whether the importer's guarantees were honoured. Running the import directly makes the
guarantees structural instead of advisory.

Three consequences worth stating, because they are the design, not accidents:

- **It is in the ONE registry** (`jack_tui::slash_menu::COMMANDS`), so the menu, `/help` and the
  interception table offer it from one source (#512) — there is no second list to drift.
- **The importer is not re-implemented.** The `takeover` verbs write through one seam
  (`takeover::Streams`); the CLI installs the stdio arm and `/takeover` installs a capture arm, so
  the strings on screen are produced by the same code that prints them to a terminal. There is no
  second rendering to drift and no stdout-versus-screen problem to solve twice.
- **The grammar is the CLI's own.** The words are parsed by clap through `slash::parse_takeover`
  into the same `TakeoverArgs` the `jack takeover` subcommand takes, so `/takeover` accepts exactly
  what the CLI accepts and refuses exactly what it refuses — including clap's own refusal of
  `--project-only --global-only` together. A second hand-written parser is what would let the two
  surfaces disagree.

The verbs are the CLI's own: `detect`, `config [--project-only|--global-only]`, and
`session <uuid|latest|list|info>`, plus `--dry-run`, `--force` and `--root DIR`. A `session` import
ends by offering to resume the imported session, exactly as the CLI's resume line does.

**A bare `/takeover` prints SHORT HELP (#736).** This reverses the earlier rule that it meant
`detect`. That rule was justified by §3.2 — recon is the always-first *command* — and it is still
the CLI's rule; what it missed is that the two surfaces have different costs. Off a terminal, `detect`
is a thing the operator asked the binary for. In-session, `/takeover` is a keystroke typed before the
operator knows what the command does, and on a real machine the recon performs the single most
expensive read the tool has: every session in the source install, thousands of rows, overwhelmingly an
observer plugin's transcripts. The least-informed keystroke must not be the most expensive one. So
the empty word list answers with the verbs, their flags, and `detect` as the next step, drawn from a
constant so nothing is scanned — and a constant that cannot regrow into the dump it replaced.

**Streams keep their meaning.** Rows land as a notice; a run that would have exited non-zero lands
as an error, so a failure is never rendered as a quiet result. A usage error is shown with clap's own
rendering, which names the offending word.

> **AWAITING OPERATOR** — #589 extends this section's listing surface: session names in the listing,
> human sizes and dates, no dead-end `… N more`, and an interactive picker whose keys are shared by
> `jack takeover session` and `/takeover session`. That is the next change, not this one.

### 6.2 `/resume` — switch to another stored session, in-session

`/resume` is the in-session door onto the loader `jack --resume <id>` and `jack --continue` already
use. It is a **switch**, not a new session: the operator stays in the same terminal, and the chosen
session's history is rendered **the way `--continue` already renders it** (#149) — the prior user
turn and its reply appear with their attribution gutter, so the resumed frame is not an empty
composer over history the model can see but the operator cannot.

| form | what it does |
|---|---|
| `/resume` | opens the **picker** over this folder's stored sessions |
| `/resume <id>` | switches straight to that session, no picker |
| `/resume <name>` | switches straight to the session the operator named with `/rename` (§6.3) |

**Scoping — this folder by default.** The picker lists the sessions recorded **in the folder the
session runs in**. A resume that silently offered every folder Jack has ever run in would be a list
of strangers. The store already keys sessions by folder — the same key the listing and `--continue`
use — so "this folder" is the store's own grouping rather than a second notion. The picker also
carries an **all-folders toggle** for the case the operator is sure they want the wider list; the
header says which scope is showing, so which list is on screen is never ambiguous.

**The list is newest first**, by last activity: the session the operator was in a minute ago is the
one they usually want back, so it is under the cursor by default.

**Each row carries four things**, so a choice can be made without opening anything:

- a **name**, or, when the session has never been named, its **first prompt** — the operator's own
  words are the best label a session has;
- the **last-active time**;
- the **message count**, so an empty or one-line session is visibly not worth resuming;
- a **short last line** — the tail of the session, which is what tells two same-folder sessions
  apart.

**Type-to-filter.** Typing narrows the list to sessions whose **name or id** contains the typed
text, case-insensitively — the same posture as the command menu (§2): a filter narrows, it does not
score, so what stays on screen is predictable. Backspace widens it again.

**The keys**, printed on the picker's footer row so they are discoverable rather than memorised:

- **`↑` / `↓`** move the cursor one row;
- **typing** filters;
- **Enter** resumes the row under the cursor;
- **Esc** cancels.

**Enter switches; it does not merge.** Before the switch the **current session is saved** — the same
write `--continue` relies on — so work done in the session being left is on disk and can be resumed
later. Then the chosen session is loaded and its history rendered. The switch is reported on the
transcript by a line naming **both** sessions, the one left and the one entered, so the operator can
always tell which session they are now typing into; a resume that named only the destination would
make the previous session vanish without saying so.

**Esc cancels and changes nothing.** The session, its history and the composer are exactly as they
were; dismissing a picker must never count as a decision.

**An empty folder says so.** When this folder has no stored sessions the picker prints
`no past sessions here` rather than drawing an empty box — an empty list and a failed list must not
look the same.

**A name that resolves to nothing is refused, not sent.** `/resume <name>` with no matching session
prints a refusal on the transcript, in the same local-rejection posture §5.2 records for an unknown
command: the text does not reach the model.

### 6.3 `/rename` — name the current session

| form | what it does |
|---|---|
| `/rename <new name>` | sets this session's display name, persists it, and updates the window title |
| `/rename` | shows the current name, or says the session has none |

The name is stored **in the session's own record**, not in a side file, so it travels with the
session and every reader sees the same value: the `/resume` picker's first column (§6.2),
`/resume <name>`, and the session listings. That is the point of putting it there — one name, one
store, no second copy to drift.

A rename is a **new fact appended** rather than an edit of the old one: the store is append-only, so
the **last** name a session carries is the name in force. Nothing is rewritten, and a resumed
session answers with the same name a live one does.

**The window title updates**, so the name is visible from the tab strip, outside the frame: renaming
a session is how the operator tells two tabs of the same folder apart.

`/rename` with **no argument** prints the current name, and says the session has none when it has
never been named — asking is not an error.

A **blank or whitespace-only** name is refused: it would leave the session named yet unaddressable
by `/resume <name>`, which is worse than having no name at all.

### 6.4 What a switch saves, and what it does not

The store is the only thing a switch writes to. **The current session is persisted before the chosen
one is loaded**, so the session being left is complete on disk; the switched-to session's history is
then read back from the same store. No transcript is rewritten, no session is merged into another,
and a session that is never resumed is exactly as it was left.

---

## 7. Non-coverage
Observes how the menu **opens**, **filters**, and **dispatches on Enter**, and that `/effort` is a
status-line surface. It does **not** establish Escape, unknown-command handling, or menu navigation
(§5); it does **not** implement the TUI side (jack-tui's #200/#190); and it does **not** decide the
day-one command set (§6, AWAITING OPERATOR).

For the #693 commands specifically: §6.2–§6.4 are **operator-specified, not observed**, so they
carry no parity capture and are not held to §2's capture-backed bar — the standing §6.1 records for
`/takeover`. They specify what `/resume`, `/resume <id or name>` and `/rename` do, the picker's
keys and columns, the empty-folder notice, the folder-scoped list and its all-folders toggle, and
what is saved before a switch. They do **not** specify the picker's pixel layout, and they do
**not** extend to any command beyond those two.
