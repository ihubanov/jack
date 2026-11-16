# Spec: Interactive TUI (M5 grading target) — PTY capture

**Area:** `area::tui` · **Issue:** #72 · **Status:** M5 observation
**Observed build:** the CLI @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the observed CLI run **interactively under a pseudo-terminal** via
`conformance/tools/capture_tui.py`, which captures the raw ANSI stream and writes a
**stripped-text** rendering. This closes the §7 gap flagged in `tui/stream-json.md`
("interactive — not reproduced; needs a PTY-driven capture harness").

> Clean-room reference material. Observation-only; no reference source read. Fixtures:
> `conformance/fixtures/tui/pty/`.

---

## 1. The capture harness (and its limits)

`conformance/tools/capture_tui.py <outdir> <seconds> [--input 'text'] -- <cmd…>`: `pty.fork` the
reference, set a 120×40 window, optionally feed one input line, capture raw ANSI, and write
`raw.ansi` + a **stripped `screen.txt`** (CSI/OSC/control sequences removed).

**Documented limitation:** this is **not** a cell-exact terminal emulator (`pyte` was unavailable).
It preserves the **visible text** (labels, hints, status tokens) but **loses inter-span spacing and
the live redraw layout** — so exact column/layout and *transient* screens (a mid-turn dialog) may
not be captured. Anything the harness could not render is marked **not reproduced** below rather
than inferred.

---

## 2. First-run onboarding *(observed)*

With a fresh config home (no `hasCompletedOnboarding`), the observed CLI shows an onboarding screen.
Stripped text (spacing collapsed by the renderer):

```
Welcome to Claude Code v1.0.0-local+g77c04285d.20261004
Let's get started.
Choose the text style that looks best with your terminal
To change this later, run /theme

❯ 1. Dark mode ✔
  2. Light mode
  3. Dark mode (colorblind-friendly)
  4. Light mode (colorblind-friendly)
  5. Dark mode (ANSI colors only)
  6. Light mode (ANSI colors only)
```

**Observations:**
- A **welcome banner** naming the product/version.
- A **numbered single-select picker** with a **`❯` cursor** on the selected row and a **`✔`** on
  the currently-effective option. (This numbered-picker + `❯` form is the observed selection idiom.)
- A **`ctrl+t`** hint on the syntax-theme line.
- The same screen includes a **rendered diff sample** (below).

**Fixture:** `tui/pty/onboarding.txt`.

---

## 3. Diff rendering *(observed, relevant to #74)*

The onboarding screen renders a **diff hunk** with per-line numbers and `-`/`+` markers:

```
 1   function greet() {
 2 -   console.log("Hello, World!");
 2 +   console.log("Hello, Claude!");
 3   }
```

**Observation:** the hunk shows context lines (number only), a **removal** (`- `), and an
**addition** (`+ `), with the line number repeated for the changed pair. Fixture `tui/pty/diff.txt`.

**Not reproduced:** the **color** of additions/removals (stripped out), word-level diff, and
multi-hunk headers (`@@ … @@`).

---

## 4. Main UI surface — input + status line *(observed)*

With onboarding/trust pre-seeded, the main screen shows (stripped):

```
✓ Anthropic marketplace installed · /plugin to see available plugins
❯ use the Bash tool to run echo tui-probe
                                    ● high · /effort
```

**Observations:**
- **Input prompt**: a **`❯ `** prefix on the composer line.
- **Startup notice line**: `✓ <message> · <action>` (here a plugin notice `· /plugin …`) — a
  **check-marked notice** with a slash-command hint.
- **Status-line token**: **`● high · /effort`** — the current effort level + its `/effort` control
  (relevant to #76). Right-aligned on the status row here.

**Fixture:** `tui/pty/main-ui.txt`.

---

## 4b. Cell-exact welcome screen *(observed, pyte)*

With **`pyte`** available (Python venv), `capture_tui.py` also writes a **cell-exact**
`rendered.txt` (spacing/layout preserved). The welcome screen (fixture `tui/pty/welcome-pyte.txt`):

- a rounded **welcome box** — `Welcome back!`, the logo, the model line (`nvidia/DeepSeek-… · Local model`)
  and the cwd;
- a right **panel**: `Tips for getting started` / `Ask Claude to create a new app or clone a repository`
  and `Recent activity / No recent activity`;
- a **notice** row (`↑ Opus now defaults to 1M context · …`);
- the **composer** (bordered) with an `❯ ` prompt and a `? for shortcuts` hint below.

**Consequence:** the pyte path supersedes the stripped renderer for layout. The permission dialog
(§5) is observed on the same path: with the composer *submitted* and a transient frame, it is
captured cell-exact as `tui/pty/permission-dialog.txt`, with the Bash variants in
`permission-dialog-bash.txt`, `permission-dialog-bash-path.txt` and
`permission-dialog-bash-compound.txt`.

---

## 5. Permission dialog — **observed** (Write/Edit, default mode)

Captured cell-exact (fixture `tui/pty/permission-dialog.txt`) for a **`Write`** call in
**`--permission-mode default`** (a Write/Edit is the canonical not-auto-approved case):

```
● Write(jack-perm-probe.txt)
──────────────────────────────────────────────────────────────
 Create file
 jack-perm-probe.txt
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
  1 hello                                  ← diff preview (line-numbered new content)
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Do you want to create jack-perm-probe.txt?
 ❯ 1. Yes
   2. Yes, allow all edits during this session (shift+tab)
   3. No

 Esc to cancel · Tab to amend
```

**Pinned details (byte-exact strings matter for #75):**
- **Header**: `● <Tool>(<basename>)` (e.g. `● Write(jack-perm-probe.txt)`).
- **Title**: `Create file` then the **path on its own line**.
- **Diff preview**: line-numbered (` 1 hello`), a **new-file** preview of the content to be written.
- **Question**: `Do you want to create <basename>?` — **basename only**, not the full path.
- **Options** (numbered, `❯` cursor on 1):
  1. `Yes`
  2. `Yes, allow all edits during this session (shift+tab)`  ← the **"allow always"** label + key
  3. `No`
- **Footer**: `Esc to cancel · Tab to amend`.

**Trigger gotchas (observed):** read-only Bash (`echo`/`ls`) is **auto-approved** → **no** dialog; the
launcher injects a beast-sage allow-list → run `--no-beast-sage` with `--permission-mode default` to
keep the gate live.

**Observation:** fixture `tui/pty/permission-dialog.txt` (cell-exact frames, pyte).

---

## 5.1 Bash permission dialog — **observed** (mutating command, default mode)

A **`Bash`** call with a mutating command (not auto-approved) shows a variant (fixture
`tui/pty/permission-dialog-bash.txt`):

```
● Bash(touch /tmp/jack-perm-probe-touched)
  ⎿  Running…
──────────────────────────────────────────────────────────────
 Bash command

   touch /tmp/jack-perm-probe-touched
   Create empty probe file in /tmp          ← the model's own `description`

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and always allow access to tmp/ from this project
   3. No

 Esc to cancel · Tab to amend · ctrl+e to explain
```

**Differences vs the Write dialog (§5):**

| | Write/Edit (§5) | Bash (this) |
|---|---|---|
| Question | `Do you want to create <basename>?` | **`Do you want to proceed?`** (generic) |
| Option 2 (allow-always) | `Yes, allow all edits during this session (shift+tab)` | **`Yes, and always allow access to <dir>/ from this project`** (the command's directory) |
| Body | a **new-file diff preview** | the **command text + the model's `description`**, under a `Bash command` title |
| Footer | `Esc to cancel · Tab to amend` | `Esc to cancel · Tab to amend · **ctrl+e to explain**` |

**Consequence for Jack:** the dialog is **tool-specific** — the question, the allow-always label
(the *session-edits* phrasing vs the *project-directory* phrasing), the body, and the footer all vary
by tool. Option 1 (`Yes`) and option 3 (`No`) are constant; **Enter confirms the `❯`-selected option**.

### 5.2 The Bash allow-always `<dir>/` is **path-derived**, and compound commands change the shape

**Path-derived (verified):** with **cwd ≠ the command path's dir** — cwd `/tmp/x`, command
`touch /var/tmp/jack-perm-probe-var2` — option 2 read
`Yes, and always allow access to **tmp/** from this project`. `tmp/` is the **command path's parent
dir** (`/var/tmp` → `tmp`), **not** cwd (`/tmp/x` → would be `x`). So the dir in the label is derived
from the **first absolute path token in the command**, not the session cwd.
*(fixture `tui/pty/permission-dialog-bash-path.txt`.)*

**Compound commands → different Option-2 shape:** for
`touch /var/tmp/jack-perm-probe-var && ls -la /var/tmp/jack-perm-probe-var`, option 2 read
`Yes, and allow access to **tmp/ and touch /var/tmp/jack-perm-probe-var commands**` — i.e. a
`allow access to <dir>/ and <command> commands` form, **not** the single-command
`always allow access to <dir>/ from this project` form.
*(fixture `tui/pty/permission-dialog-bash-compound.txt`.)*

**Consequence:** Option 2 is not one string — it is **rendered per command shape**:
- single mutating command → `Yes, and always allow access to <first-abs-path-parent>/ from this project`
- compound command → `Yes, and allow access to <dir>/ and <command> commands`

**Not reproduced:** only the **2-part `A && B`** compound case was observed. The **general compound
grammar** — pipelines (`A | B`), `;`/`||` separators, and 3+ part compounds — is **not established**;
the "rendered per command shape" rule above is the observed `A && B` instance, **not** a general
grammar. Treat a generalized split rule as **best-effort** until captured.

**Observation:** verified from the pyte frames (harness by jack-tools).

**Observation:** fixtures `tui/pty/permission-dialog.txt` (Write) and `permission-dialog-bash.txt`.

---

## 6. Keybindings — **partially observed**

- **On the permission dialog** (§5/§5.1): `Esc` = cancel, `Tab` = amend, `shift+tab` = the
  "allow all edits this session" option, and `ctrl+e` = **explain** (Bash dialog footer).
- **In onboarding** (§2): `ctrl+t` toggles the syntax theme.
- The composer carries a **`? for shortcuts`** hint (→ a keybinding overlay, not opened here).

---

## 7. Not reproduced (this harness) — **do not infer**

- **Streaming render** — how assistant text/`thinking`/tool output animate into the transcript.
  The **capture harness** could not reproduce the animation (it strips control sequences and loses
  the live redraw), so the *reference's* exact animation is **not** an inferred pin. Streaming is
  nonetheless **in scope for Jack** (#229): the interactive launch renders each text delta and the
  tool-call lifecycle as it arrives, rather than replaying the finished turn. Jack's pacing/layout
  is its own choice; only the property that output appears **as it streams** (not all at once at
  the end) is required, and it is verified by execution against a scripted SSE provider.
- **Model picker** (`/model`) and the effort `/effort` picker.
- **Status line** beyond the effort token (model name, context usage, cost).
- **Diffs** — colors, word-level, multi-hunk headers (only §3's sample + §5's preview were seen).
- **A Bash (non-safe) permission dialog** — not separately captured (Write/Edit shown in §5).
- **The `? for shortcuts` overlay** contents.

**Consequence for Jack / M5:** the onboarding (§2), main-ui tokens (§4), welcome screen (§4b), the
**permission dialog (§5)**, and the §6 keybindings are the observed pins; §7 must **not** be inferred.
