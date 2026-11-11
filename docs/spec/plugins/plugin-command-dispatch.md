# Spec: plugin-provided slash commands — name, dispatch, `$ARGUMENTS`, listing, collisions

**Area:** `plugins` · **Issue:** #535 (dispatch of a `--plugin-dir` root's `commands/*.md`)
**Status:** M-observation — every claim is an **execution** of the running reference; no reference
source was read
**Observed build:** the TUI banner and the billing header both report
`1.0.0-local+g5d70b8000.dirty.20261110` — **NOT the held pin `77c04285d` (20261004)**. The running
bundle is newer and dirty; the pin is **not advanced** by this page, and the vintage caveat is the
same one the other reference pages carry.
**Oracles:** (a) the non-interactive entrypoint `node dist/cli.mjs -p "<prompt>"` with
`ANTHROPIC_BASE_URL` at `conformance/tools/capture_gateway.py` — the **request body** is the
evidence of what the command injected; (b) the PTY harness `conformance/tools/capture_tui.py`
(pyte, 120×40) and a key-script variant for the `/help` tabs.
**Fixtures:** `conformance/fixtures/plugins/plugin-command-dispatch.txt` (E1–E10, the request
bodies and negative results) and `conformance/fixtures/plugins/plugin-command-menu.txt` (P1–P9, K1,
the cell-exact grids).

> **Why this page exists.** `docs/spec/core/slash-dispatch.md` pinned the built-in/skill resolver
> and declared plugin commands out of scope (#158–#161). `docs/spec/plugins/plugin-load-path.md`
> §2.7 observed that `commands/*.md` **loads**, and declared dispatch unobserved. This page closes
> that gap with the four axes #535 needs: the invocation name, `$ARGUMENTS`, registration, and
> collisions. Every axis is marked **OBSERVED** or **UNMEASURED** — inference is never presented as
> observation.

---

## 1. The contract at a glance

| # | Axis | Observed rule | Evidence |
|---|---|---|---|
| 1 | Invocation name | `/‹plugin›:‹command›` — the manifest `name`, a colon, the command file stem. The **bare** `/‹command›` never resolves a plugin command. | E1, E2, P1, P2, P8 |
| 2 | `$ARGUMENTS` | Every literal `$ARGUMENTS` in the body is replaced by the text after the command, as one string; no token → the text is appended as `ARGUMENTS: <text>`; no args → `$ARGUMENTS` becomes the empty string and `<command-args>` is omitted. | E1, E3, E4, E5 |
| 3 | Registration | The command is listed in the `/` menu as `/‹plugin›:‹command›`, annotated `(‹plugin›)`, at load time — no install or refresh. Description: frontmatter `description`; if missing/empty, the **first body line**. The model-facing skills reminder is narrower: only a **non-empty frontmatter `description`** qualifies. | P1, P4, P5b, P9, K1, E1, P6 |
| 4 | Collisions | Namespace disjointness. A built-in keeps its bare name, the plugin command is reached namespaced; both are listed. Within one plugin, `<plugin>:<name>` resolves the **command** over a same-named skill. | E6, E7, E8, E9, E10, P7, K1 |

**The expansion is the same on both surfaces.** The interactive dispatch (P2) and the `-p`
dispatch (E1) posted the same `<command-message>` block, byte-for-byte in shape:

```
<command-message>cmdplug:probe-cmd</command-message>
<command-name>/cmdplug:probe-cmd</command-name>
<command-args>ALPHA BETA</command-args>

PROBEBODY-START
arg1=[ALPHA BETA]
PROBEBODY-END
```

**Observation:** E1 (`-p`), P2 (interactive, the request body of the dispatched turn).

---

## 2. Axis 1 — name form and namespacing (OBSERVED)

### 2.1 The invocation spelling

`-p "/cmdplug:probe-cmd ALPHA BETA"` resolves and runs `commands/probe-cmd.md`: the turn carries
the body above, and the reference records its own usage ledger entry under the namespaced name
(`skillUsage: {"cmdplug:probe-cmd": …}` in the scratch config). Exit 0, a model request is made.

**Observation:** E1.

The same spelling works interactively: typing `/cmdplug:probe-cmd ALPHA BETA` and Enter renders
the command line, runs the turn, and the gateway receives the same block. A second root (`collide`)
dispatches its own `/collide:emptydesc GO` the same way.

**Observation:** P2, P6.

### 2.2 The bare name does NOT resolve a plugin command

`-p "/probe-cmd ALPHA BETA"` ends the turn with `Unknown skill: probe-cmd`, exit 0, and **no model
request**. Interactively the refusal is printed as well, and the plugin command does not run.

**Observation:** E2 (`-p`), P8 (interactive: `❯ Unknown skill: probe-cmd`, then
`● Args from unknown skill: SOMETHING`).

### 2.3 What the listing displays

The `/` menu row is the namespaced name followed by the plugin name in parentheses and the
description:

```
  /cmdplug:probe-cmd       (cmdplug) PROBEDESC-FRONTMATTER one $ARGUMENTS occurrence
```

The injected `<command-name>` is the slash-prefixed namespaced name (`/cmdplug:probe-cmd`); the
`<command-message>` value is the namespaced name without the slash (`cmdplug:probe-cmd`).

**Observation:** P1, E1.

---

## 3. Axis 2 — `$ARGUMENTS` substitution (OBSERVED)

The **entire text typed after the command** is the argument string. The observed rules:

1. **One occurrence** — `commands/probe-cmd.md` body `arg1=[$ARGUMENTS]` with
   `/cmdplug:probe-cmd ALPHA BETA` → `arg1=[ALPHA BETA]`.
   **Observation:** E1.
2. **Every occurrence** — a body with two `$ARGUMENTS` tokens gets the same string in both:
   `first=[ONE TWO]` / `second=[ONE TWO]`.
   **Observation:** E3.
3. **No token in the body** — the body is emitted **unchanged**, then the reference appends
   `\n\nARGUMENTS: <text>` after it:
   ```

   ...
   NOTOKEN-END


   ARGUMENTS: GIVENARGS
   ```
   **Observation:** E4 (and P6, whose body had no token and received `GO`).
4. **No arguments typed** — `$ARGUMENTS` becomes the **empty string** (`arg1=[]`), and the
   `<command-args>` element is **omitted entirely** (the block jumps from `</command-name>` to the
   blank line and the body).
   **Observation:** E5.

**UNMEASURED:** argument quoting/escaping, trimming of leading/trailing whitespace, collapsing of
internal whitespace (`ALPHA BETA` is identical under every one of those rules), and any
frontmatter key other than `description` (e.g. `argument-hint`, `allowed-tools`).

---

## 4. Axis 3 — help and listing registration (OBSERVED, with one UNMEASURED surface)

### 4.1 It is registered per `--plugin-dir` load, with no install step

The commands are in the `/` menu on the first `/` of the session that passes `--plugin-dir`. The
scratch config home gained no install record for them (`plugins/marketplaces/` stayed empty — no
`installed_plugins.json`, no `known_marketplaces.json`, no cache entry), and the session's own
marketplace fetch failed (network-isolated) without affecting the menu. `--debug` independently
reported `Loaded 6 commands from plugin cmdplug default directory` /
`Total plugin commands loaded: 6`.

**Observation:** P1; the load counters in the #282 capture (`plugin-payload-kinds.txt` E11) are the
same load path.

### 4.2 The description: frontmatter, else the first body line

- Frontmatter `description:` present and non-empty → that text is the menu description
  (`/cmdplug:probe-cmd … PROBEDESC-FRONTMATTER …`). **P1.**
- Frontmatter `description:` present but **empty** → the **first body line** is used:
  `/collide:emptydesc   (collide) EMPTYDESC-BODY-FIRST-LINE`. **P4.**
- **No frontmatter at all** → the first body line is used:
  `/cmdplug:nodesc   (cmdplug) NODESC-FIRST-LINE-SHOULD-BE-DESCRIPTION`. **P5b.**

### 4.3 The menu is a filtered, truncated view

Typing more narrows the list; the filter matches the typed text against the **name and/or
description**, case-insensitively (`/collide` matched `…COLLIDE` inside descriptions; `/help`
matched the built-in name and the plugin row). The unfiltered `/` menu displayed **six** rows in
the observed 120×40 grid even though more commands matched, while a filtered query surfaced rows
that were not visible unfiltered (`/collide`, `/nodesc`, `/dual`).

**Observation:** P1, P4, P5b, P9, K1.

**UNMEASURED:** the exact row cap / ranking rule of the unfiltered menu (whether it is a top-N
window, a score floor, or scrolling — the observed grid simply showed no more rows).

### 4.4 `/help` is a tabbed panel; the `custom-commands` tab is UNMEASURED

`/help` + Enter opens the panel on the **`general`** tab (`general  commands  custom-commands`),
which is a keyboard-shortcut reference. A TAB (or a Right-arrow from `general`) reached the
**`commands`** tab, which is headed `Browse default commands:` and listed built-in default commands
(`/add-dir`, `/agents`, `/branch`, …). Further TAB/Right keys in the same runs did not reach
`custom-commands`, and that tab was never selected.

**Observation:** P7 (`general`), K1 (`commands` tab; the tab transition).

**UNMEASURED:** whether the `custom-commands` tab lists plugin commands, and what it prints. A tab
whose name suggests it is **not** evidence that it does.

### 4.5 The model-facing skills reminder is a different, narrower list

The `-p` and interactive turns carry a `<system-reminder>` catalog of skills the model may invoke
with the `Skill` tool. Plugin **commands** appear there as
`- ‹plugin›:‹command›: ‹description›` — but only when the frontmatter `description` is non-empty:
`cmdplug:probe-cmd` is present, `cmdplug:nodesc` (no frontmatter) and `collide:emptydesc` (empty
description) are **absent**, while both are visible in the slash menu.

**Observation:** E1 and P6 request bodies; P5b and P4 menus.

So the two surfaces disagree by design (or by accident): the **menu** falls back to the first body
line; the **model catalog** requires a frontmatter description.

---

## 5. Axis 4 — collisions with built-ins and skills (OBSERVED)

### 5.1 A built-in keeps the bare name; the plugin command is namespaced

The menu lists **both** rows side by side — `/help` (`Show help and available commands`, built-in)
and `/cmdplug:help` (`(cmdplug) PROBEDESC-HELPCOLLIDE …`, plugin). Nothing is shadowed,
de-duplicated, or warned about. Enter on `/help` opens the help panel (built-in behaviour);
`/cmdplug:help HELPARGS` dispatches the plugin command's body; `-p "/help"` is `Unknown skill:
help` with no model request.

**Observation:** K1 (both menu rows), P7 (built-in), E10 (namespaced plugin), E8 (`-p` bare).

### 5.2 A bundled skill keeps the bare name; the plugin command is namespaced

`-p "/orchestrate SKILLARGS"` expands the **bundled orchestrate skill** (the `# Orchestrated
Analysis:` block), not the plugin's `commands/orchestrate.md`. The plugin's command is reached as
`/cmdplug:orchestrate ORCHARGS`, whose body is the one that runs.

**Observation:** E6 (skill wins bare), E7 (plugin wins namespaced).

### 5.3 Within one plugin, the COMMAND wins a same-named skill at the namespaced spelling

A root shipping **both** `commands/dual.md` and `skills/dual/SKILL.md`: `/cmdplug:dual DUALARGS`
delivers `COMMANDBODY-…` (the command), not `SKILLBODY-…`. The menu shows **one** `/cmdplug:dual`
row — the command's description (P9) — while the model-facing skills reminder lists **two** lines
with the **same** namespaced name, one per description (command line first, skill line later).

**Observation:** E9 (dispatch + catalog), P9 (single menu row).

### 5.4 The residual

**UNMEASURED:** two plugin roots whose `plugin.json` declare the **same `name`** and ship the same
command name — the prefix itself collides. Also unmeasured: a plugin command colliding with a
**repository** `.claude/commands` command, and a marketplace-installed plugin (as opposed to
`--plugin-dir`). These are the same residuals #158 §4 names for the agent roster.

---

## 6. What an implementation must match

1. **Name.** A `--plugin-dir` root's `commands/<stem>.md` is invoked as
   `/‹manifest name›:‹stem›`; the manifest `name` is the namespace. The **bare** `/‹stem›` must not
   resolve a plugin command — it continues to resolve as the built-in/skill lookup it already is.
2. **Both surfaces.** The namespaced command dispatches on the interactive path **and** on `-p`;
   the injected text is identical in shape on both.
3. **The turn text.** Emit, in order:
   `<command-message>‹plugin›:‹name›</command-message>`,
   `<command-name>/‹plugin›:‹name›</command-name>`,
   `<command-args>ARGS</command-args>` **iff** at least one argument was typed, then a blank line,
   then the expanded body.
4. **Substitution.** Replace **every** literal `$ARGUMENTS` in the body with the full argument
   string; with no arguments it is the empty string. If the body has **no** token and arguments
   were typed, append `\n\nARGUMENTS: <text>` after the body.
5. **Listing.** Add a slash-menu row named `/‹plugin›:‹name›` annotated `(‹plugin›)`, with the
   description from frontmatter `description:` when non-empty, else the **first body line** — in
   the same registry that feeds `/help` (#512), so menu and `/help` cannot drift.
6. **Model catalog.** Advertise plugin commands to the model as
   `- ‹plugin›:‹name›: ‹description›` **only when the frontmatter description is non-empty**; a
   first-body-line fallback does **not** qualify there. (This asymmetry is observed, not endorsed;
   an implementation may choose to mirror it, but it must not claim parity if it does not.)
7. **Collisions.** Do not add a precedence rule that makes either entry unaddressable. Built-ins and
   bundled skills keep their bare names; plugin commands answer only to the namespaced spelling; a
   command outranks a same-named skill of the **same plugin** at that spelling.
8. **No invented `/help` row.** The reference's `custom-commands` tab was not observed; Jack may
   surface plugin commands in `/help` per #512's single-registry rule, but that is a **Jack design
   consequence, not reference parity** (the same standing as `/quit` in `slash-dispatch.md` §5).

---

## 7. Non-coverage (explicit)

- **`/help` `custom-commands` tab** — not reached (§4.4).
- **Marketplace-installed plugins** — only `--plugin-dir` roots were probed; all other plugin
  sources are unmeasured here.
- **Duplicate `plugin.json` names**, plugin-vs-repository-command collisions (§5.4).
- **Argument quoting / trimming / whitespace rules**; frontmatter keys other than `description`.
- **Menu cap/ranking rule** for an unfiltered query (§4.3).
- **Command body semantics beyond substitution** — e.g. `!`-prefixed shell lines, `@`-file
  includes, or other template constructs were not probed; only the plain-text body was used.
- **Refresh mid-session** — whether a `commands/*.md` change after load is picked up was not probed.
- **The unknown-skill model call.** P8 printed the refusal and the client also posted one
  `/v1/messages` whose entire user content is `Unknown skill: probe-cmd` (24 chars) against a
  959-char system prompt. Whether that request is the unknown-command handler or an unrelated side
  call is **not discriminated**; it is recorded, not interpreted. Jack's #213 property (an
  unresolved name is never sent to the model) is a Jack requirement, not a claim about this call.

---

## 8. Revision

2026-11-11 — first observation of plugin-command dispatch (#535): the four axes above, from
`-p` request bodies (E1–E10) and PTY grids (P1–P9, K1). Supersedes the "dispatch unobserved"
non-coverage in `docs/spec/plugins/plugin-load-path.md` §4 and the "plugin-supplied commands are
out of scope" scope note of `docs/spec/core/slash-dispatch.md` — for the `--plugin-dir` load path
only. Observed build `1.0.0-local+g5d70b8000.dirty.20261110`, not the held pin; no pin advanced.
