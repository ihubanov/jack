# Provenance — tui — #202 workspace-trust dialog

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | The pre-session **workspace-trust** question is asked through a framed, centred **numbered selector**: a full-width `─` rule; header `Accessing workspace:`; the workspace **path**; a safety-check body (*"Quick safety check: Is this a project you created or one you trust? …"*); *"Claude Code'll be able to read, edit, and execute files here."*; `Security guide`; two numbered options `1. Yes, I trust this folder` / `2. No, exit` with a `❯` chevron; footer `Enter to confirm · Esc to cancel`. | Ran the reference (`dist/cli.mjs` @ 77c0428) interactively under the PTY harness `conformance/tools/capture_tui.py` (120×40, pyte cell-exact frames) in an **untrusted** directory, after onboarding had run in the same config home. The frame was captured verbatim. No reference source read. | `docs/spec/tui/workspace-trust.md` §1 | `conformance/fixtures/tui/pty/workspace-trust.txt` |
| 2026-10-14 | The trust selector's **default is option 1** (`❯ 1. Yes, I trust this folder`); **↓ moves the selection** (observed the chevron move to `2. No, exit`); **Enter confirms** the selected option (over `2. No, exit` the process ended); **Esc cancels** (named in the footer). **Not established:** digit keys (a `2` press left the selection on 1), ↑-wrap, the exact Esc effect, and the `Security guide` affordance. | Same harness driven by a scripted key sequence; the chevron's position was read per frame. | `docs/spec/tui/workspace-trust.md` §1.1–§1.2 | `conformance/fixtures/tui/pty/workspace-trust.txt` |

**Jack design is NOT a row here.** Jack's intent — render the trust question via the permission-dialog
component, and the fact that Jack asks it before the TUI exists (`main.rs:447` vs `:504`) so it became a
`read_line` — is stated in the spec page §3, separated from this observation axis. #188's behaviour
(non-interactive FAILS, loud refusal, first run untrusted, no bypass) is unchanged.
