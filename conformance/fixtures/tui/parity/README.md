# `fixtures/tui/parity` — recorded reference grids for the TUI parity gate (#133)

The stable oracle for `conformance/tools/tui_parity_gate.py --baseline`. Each file is one step's
pyte grid (120×40) from a recording run of the pinned reference through a real PTY on the script
in `conformance/tools/tui_parity_script.txt`. The gate normalises every grid it compares — both
sides, including these files — so a stale normalisation only ever makes the gate stricter:

```
paint
type hello world
submit
ctrl-c
```

They are **derived** fixtures, not primary evidence: the raw, verbatim captures live one directory
up in `fixtures/tui/pty/`. Normalisation is the gate's own (`normalise()`): trailing cursor pad,
version string, session id, the random spinner verb, the model's reply wording (masked to
`● <REPLY>`), the launcher preamble above the first UI row, wrapped reply continuations, the
transient `MCP server failed` status segment, and the toxic/`irc` transcript's speaker nick
(`[hh:mm] <nick> text` → `[hh:mm] <n> text`). That last one is HOST IDENTITY, not product copy:
`ui.nick` is unset and `USER` is unseeded, so the handle is the recording host's login and a
runner renders its own. Only the operator's nick is masked; `<jack>` is a constant and stays
literal, so the two speakers are still distinguishable. Everything else is cell-exact.

## Why recorded, not a live reference

The live reference is a **flaky oracle**: measured at ~1 startup crash in 4 runs, and its
git-aware greeting is filled in asynchronously, so a fixed settle window made even
reference-vs-reference diverge. A recorded baseline removes both from the scored path; the
reference itself still reproduces the baseline (that is the PASS control below).

## The controls this baseline must keep honest

| control | expectation |
|---|---|
| `--baseline . --jack <reference>` | **PASS** — the reference reproduces its own recorded grids. If this fails, the baseline or the normalisation is nondeterministic; fix that before trusting any Jack result. |
| `--baseline . --jack <stand-in with a known defect>` | **FAIL** at the specific step (e.g. a composer that does not echo typed keys fails at `type hello world`). |
| `--baseline . --jack <jack>` | the measurement; a FAIL is a finding, not a gate bug. |

## Preconditions the gate sets (declared, not hidden)

- The driven command runs in a **fresh clean git repo** (`/tmp/tui-parity-fixture`, branch `main`,
  one commit), not in the gate's own working tree — otherwise the session greeting quotes the
  caller's uncommitted changes and the fixture moves whenever the gate is edited.
- Each side runs under its **own fresh, seeded `HOME`** (`seeded_home()`): `.claude-local/.claude.json`
  carries `hasCompletedOnboarding` so the reference skips its first-run theme picker, and everything
  else is empty so no per-project history accumulates. This is not cosmetic. Measured on this
  machine, the SAME reference binary draws its framed welcome panel on the first launch per `HOME`
  and a bare composer on later launches — the recorded baseline's own PASS control failed on
  exactly that after a handful of probe runs in the operator's home. A per-side scratch home makes
  every run a first run, so the startup frame is a constant. The reference's banner is ALSO dropped
  from the compared rows (`_DECLARED_MARKS`), belt-and-braces for the same class of leak.
- Jack's first-run **workspace-trust** question is pre-answered in a scratch
  `JACK_CONFIG_DIR` (`trusted-workspaces.json`). The reference has no such prompt. Comparing
  screens across a modal would measure the modal, not the TUI.
- Reply wording is model output and is masked. Post-`submit` frames are therefore compared as
  STRUCTURE, not cells: the typed prompt must appear in the transcript and the composer must be
  cleared. Everything before `submit` (paint, type) is cell-exact.

## Non-coverage

Window resize, scrollback, wide/CJK text, any key sequence not in the script, first-run
onboarding/trust flows, and live-model reply text. A PASS here is 120×40 parity for this one
script — nothing wider.

**This gate cannot fail a no-op Ctrl-C.** `ctrl-c.txt` is byte-identical to `submit.txt`
(771 B, blob `4e4070f1`), and `manifest.json` records `oracle_exited_on_ctrl_c: false` — the
reference neither exited nor changed its grid, so the step is a no-op on both sides and a Jack
whose Ctrl-C does nothing passes it for exactly the same reason. This baseline is therefore
**not coverage for T-38's dialog semantics** (Ctrl-C resolving an open dialog); the discriminating
step — Ctrl-C with a dialog open, asserting a specific recorded observable (dismiss / exit /
no-op), with no preference among the three — is a new capture belonging to #133/T-38, not to this
fixture set. Do not cite this gate as T-38 coverage, and do not "fix" it by editing `ctrl-c.txt`.

## CI wiring (and what it was measured against)

The `tui-parity` job in `.gitlab-ci.yml` runs `--self-test` and then the recorded-baseline form on
every change to the TUI crates, this tool, the script, or these fixtures. It builds the binary with
`-p jack-cli --features tui` — a build without that feature has no interactive path, so the gate
would report an empty grid (a divergence, correctly, but a meaningless one).

`pyte` is pinned to **0.8.2**, the version that recorded these grids. Both sides are rendered by
the same emulator, so a version change could move cells on BOTH sides and still compare equal —
a vacuous PASS. If the pin moves, re-record and re-prove the controls.

Measured 2026-10-22 against the **CI-built shipped binary** from `main` `36250de7` (the `build`
job's artifact, not a local build): **`TUI PARITY: PASS`**. The paired control is the same binary
built WITHOUT `--features tui`: **`TUI PARITY: FAIL`**, `[paint] jack rendered NOTHING (empty
grid) — divergence, not a skip`. The historical FAIL-on-Jack evidence (the gate's first run at
`236f12a`) stays in `docs/provenance/ci/133-tui-parity-gate.md`; this section records that the
gate is now wired, not that Jack always failed.

## Re-recording

```
CLAUDE_LOCAL_NO_AUTO_UPDATE=1 /tmp/ptyenv/bin/python \
  conformance/tools/tui_parity_gate.py --record conformance/fixtures/tui/parity \
  --jack <path-to-pinned-reference> --script conformance/tools/tui_parity_script.txt
```

`manifest.json` records the window, script, oracle path and whether the oracle exited on Ctrl-C.
Re-record only when the reference is deliberately re-pinned; a baseline re-recorded to make a
failing comparison pass is the thing this gate exists to prevent.

The recording is reproducible because the gate seeds the HOME itself (`seeded_home()`); measured
on 2026-10-22, two consecutive `--record` runs into different directories produced byte-identical
step files. If that stops being true, fix the seeding — do not re-record until the two runs agree.
