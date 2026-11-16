# Spec: Workspace-trust dialog (the pre-session trust question)

**Area:** `area::tui` · **Issue:** #202 (register row **H-08S**) · **Status:** M-observation (observed;
implementation is jack-tui + jack-tools under #202)
**Observed build:** the CLI @ `77c0428` (`dist/cli.mjs`, run interactively)
**Anchor:** every `path:line` is declared at **`0b0d8228`** (`origin/main` when this page was written).
**Oracle:** the PTY harness `conformance/tools/capture_tui.py` (120×40, pyte cell-exact frames), run
in an **untrusted** directory. Fixtures: `conformance/fixtures/tui/pty/workspace-trust.txt` (the
dialog) and `conformance/fixtures/tui/workspace-trust-record.json` (the persisted record §4 + the `-p`
capability probes §5). The §4/§5 evidence is a read-only inspection of the observed CLI's own config
home plus controlled `-p` runs through `/tmp/jack-fleet/probe-run`.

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

- The trust question is rendered by the TUI's **dialog component**
  (`crates/jack-tui/src/permission_dialog.rs`; its `workspace_trust_dialog_matches_the_fixture_shape`
  test is at `:725–726`) rather than the bare `read_line` teletype prompt it used to use. The
  **strings** come from this fixture, the way the permission-dialog strings came from observation
  in #75.
- **Ordering, as shipped:** trust *resolution* still runs first — `main.rs:1739`
  (`let trust = match workspace_trust(&cli)`) — while `interactive::run_interactive` is at
  `main.rs:1845`. So the TUI does not exist yet when resolution runs; an interactive TTY run
  therefore returns `Untrusted` without prompting (`main.rs:2082–2083`) and `run_interactive` asks
  through the dialog once the screen is up. The former bare `read_line` in `workspace_trust` was
  retired by that move (`main.rs:2076–2078`). The observed CLI evidently has no such problem.
- **#188 behaviour is unchanged:** non-interactive still **FAILS** rather than hanging; the refusal
  stays **loud and named**; first run defaults to **not trusted**; there is **no bypass**. This page
  observes the observed CLI's *dialog*; it does not alter #188's resolution rules.

---

## 4. The persisted trust record (observed)

The answer to the trust question is persisted in the config home's **`.claude.json`**, under a
`projects` map keyed by directory:

```
<config-home>/.claude.json
└── projects
    └── "<absolute path of the cwd>"   ← the key IS the directory path, verbatim
        ├── hasTrustDialogAccepted: true|false   ← the trust decision
        └── …a per-project record (allowedTools, mcpServers, last* telemetry, …)
```

| part | observed rule |
|---|---|
| container | top-level `projects` object in `<config-home>/.claude.json` |
| key | the **absolute path** of the directory the CLI was run in — one entry per directory *seen* |
| trust field | `hasTrustDialogAccepted` (boolean): `true` = trusted; `false` = **seen but not trusted** (a real, persisted state) |
| siblings | the trust flag is **not** a bare boolean — it sits inside a per-project record that also carries `allowedTools`, `disabledMcpjsonServers`, `enabledMcpjsonServers`, `hasClaudeMdExternalIncludesApproved`/`…WarningShown`, `mcpServers`/`mcpContextUris`, `exampleFiles`, and a block of `last*` usage telemetry (`lastModelUsage`, `lastCost`, `lastSessionId`, `lastSessionMetrics`, …). The sibling set varies per entry. |

**Observation (distribution, verified):** in one config home's `.claude.json`, `projects` held **60**
entries — **31** with `hasTrustDialogAccepted: true` and **29** with `false`. So `false` is a durable
state the CLI writes, not a transient: a directory can be *seen* without being trusted.

**Observation:** fixture `tui/workspace-trust-record.json` §`record`.

### 4.1 Trust is an interactive-path artifact (observed)

A clean non-interactive run in a **fresh, un-seeded** config home and cwd wrote **no** `projects`
entry at all:

- **S-H08S-a** `-p "say ok" --output-format json` (via `/tmp/jack-fleet/probe-run`), empty
  `CLAUDE_CONFIG_DIR`, cwd not previously seen → rc 0; top-level keys were only
  `firstStartTime, migrationVersion, opusProMigrationComplete, sonnet1m45MigrationComplete, userID`
  — **`projects` absent**.

This matches §1: the trust question is asked only on the **interactive** path (in a PTY). `-p` skips
the dialog (§`perm/permission-model.md` §1) and therefore records nothing. The trust record is written
by a **dialog acceptance**, not by merely running a command in the directory.

---

## 5. Untrusted capability under `--print` (probed — inconclusive on the axes tested)

The register row asks what an **untrusted** workspace *can do* differently. Two project-scoped
mechanisms were probed under `-p`, pre-seeding the cwd's `hasTrustDialogAccepted` to **false vs true**
and comparing the tool result:

| probe | project-scoped config in the cwd | observed |
|---|---|---|
| **S-H08S-b (hook)** | `<cwd>/.claude/settings.json` with a `PreToolUse` hook echoing a sentinel | sentinel **absent for either** trust state |
| **S-H08S-c (permission rule)** | `<cwd>/.claude/settings.json` = `{"permissions":{"deny":["Bash"]}}`, under `--permission-mode default` **and** `bypassPermissions` | `Bash` **ran** (result `hello-h08s`), `permission_denials: []` **for either** trust state, in **both** modes |

**Reading (honest, negative):** under `-p` this build exposed **no** trust-gated capability difference
in either probed axis — the project hook and the project deny rule did not activate for *either* trust
state. This is recorded as an **inconclusive** probe, not as "trust gates nothing": project-scoped
settings may simply not load under `-p` (the axis would then be vacuous). The trust gate that *is*
observed is the **interactive dialog**, which blocks **all** work until answered (§1) — there is no
"untrusted session" to compare against.

**Observation:** fixture `tui/workspace-trust-record.json` §`untrusted_capability_probe`.

---

## 6. Non-coverage
Observes the observed CLI's trust **dialog** (framing, wording, options, default, three keys) and the
**persisted record** (§4). It does **not** establish the unobserved keys (§1.2), the exact ANSI
styling/colour, the `Security guide` affordance, **which** of the dialog answers writes
`hasTrustDialogAccepted: false` vs leaving the entry absent, or a genuine trust-gated capability
difference on the **interactive** path (§5 tested only `-p`). It does not change #188, and it does not
decide Jack's reordering.
