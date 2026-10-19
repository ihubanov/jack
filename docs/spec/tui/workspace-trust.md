# Spec: Workspace-trust dialog (the pre-session trust question)

**Area:** `area::tui` · **Issue:** #202 · **Status:** M-observation (observed; implementation is
jack-tui + jack-tools under #202)
**Observed build:** the CLI @ `77c0428` (`dist/cli.mjs`, run interactively)
**Oracle:** the PTY harness `conformance/tools/capture_tui.py` (120×40, pyte cell-exact frames), run
in an **untrusted** directory. Fixture: `conformance/fixtures/tui/pty/workspace-trust.txt`.

> Clean-room reference material. Every claim is an **observation** of the running binary; no
> reference source was read. Companion to the permission dialog (`docs/spec/tui/interactive.md` §5)
> and the onboarding theme picker (`pty/onboarding.txt`).

---

## 1. What the observed CLI renders (observed)

Run in a directory it has not seen, **after** onboarding (theme chosen), the observed CLI shows a framed,
centred overlay — captured verbatim:

```
────────────────────────────────────────────────────────────────────────────────────
 Accessing workspace:

 <workspace>

 Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source
 project, or work from your team). If not, take a moment to review what's in this folder first.

 Claude Code'll be able to read, edit, and execute files here.

 Security guide

 ❯ 1. Yes, I trust this folder
   2. No, exit

 Enter to confirm · Esc to cancel
```

Structure, top to bottom:

| part | observed |
|---|---|
| **rule** | a full-width `─` line above the block |
| **header** | `Accessing workspace:` |
| **subject** | the workspace **path**, on its own line |
| **body** | the safety-check paragraph: *"Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team). If not, take a moment to review what's in this folder first."* |
| **warning** | `Claude Code'll be able to read, edit, and execute files here.` |
| **affordance** | `Security guide` |
| **options** | a **numbered** list, a `❯` chevron on the selected row:<br>`❯ 1. Yes, I trust this folder`<br>`  2. No, exit` |
| **footer** | `Enter to confirm · Esc to cancel` |

**Observation:** fixture `tui/pty/workspace-trust.txt`.

### 1.1 Which option is default
The chevron **starts on option 1** — `❯ 1. Yes, I trust this folder`. (This is the *reference's*
default; see §3 for Jack's, which is pinned by #188 and unchanged.)

### 1.2 What each key does (observed)
- **↓ (Down arrow)** — **moves the selection**; observed the chevron move from `1. Yes…` to `2. No, exit`.
- **Enter** — **confirms the selected option**; with `2. No, exit` selected, Enter ended the process.
- **Esc** — cancels the question (the footer names it: `Esc to cancel`).

**Not established (recorded, not filled in):** whether **digit keys** select an option (a `2`
keypress left the selection on option 1), whether **↑ wraps**, and the exact effect of **Esc**
(exit vs. re-ask). The `Security guide` label's behaviour (a link? a key?) is also unobserved.

---

## 2. How this differs from the other two frames
`pty/onboarding.txt` (the theme picker) and this dialog are the **same shape**: a framed, centred,
**numbered** selector with a `❯` chevron, answered with **Enter**. They differ in content, not in
mechanism — the observed CLI asks **pre-session** questions through one framed-selector pattern.

---

## 3. Jack design (NOT an observation — stated separately)

This is Jack's intent under #202; it is **not** evidence about the observed CLI:

- Jack should render the trust question with the **same dialog component** as the permission
  prompt (`crates/jack-tui/src/permission_dialog.rs`), not the bare `read_line` teletype prompt it
  uses today. The **strings** should come from this fixture, the way the permission-dialog strings
  came from observation in #75.
- **Why it is a `read_line` today:** Jack resolves trust at `main.rs:447`, while
  `interactive::run_interactive` is at `:504` — **the TUI does not exist yet** when the question is
  asked. The observed CLI evidently has no such problem. **Reordering that is jack-tui + jack-tools work
  under #202, not this page's.**
- **#188 behaviour is unchanged:** non-interactive still **FAILS** rather than hanging; the refusal
  stays **loud and named**; first run defaults to **not trusted**; there is **no bypass**. This page
  observes the observed CLI's *dialog*; it does not alter #188's resolution rules.

---

## 4. Non-coverage
Observes the observed CLI's trust **dialog** (framing, wording, options, default, three keys). It does
**not** establish the unobserved keys (§1.2), the exact ANSI styling/colour, the `Security guide`
affordance, or how the observed CLI persists the answer. It does not change #188, and it does not decide
Jack's reordering.
