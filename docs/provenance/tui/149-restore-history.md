# Provenance — tui — #149 a restored session renders its history

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | A restored session (`--continue`/`--resume`) renders its prior turns into the transcript, not an empty one. Before: `interactive.rs` loaded `session.history()` into the model `history` but only ever emitted **new** turn messages, so `TuiUi`'s transcript started empty. The fix renders the loaded history through the same `emit_messages` a live turn uses (so restored turns carry the #145 `You:`/`Jack:` attribution). | **Observed** from the #149 measurement (split out of #145 item 6): `--continue` **did** resume (one `.jsonl`, same session id) but the startup frame was an **empty transcript** — the session is loaded and simply not drawn. The reference's rendered restored-session was **not** observed (non-coverage). The *how much history* rule (all vs a tail) and the reuse of #145 attribution are **Jack's own** | `docs/spec/tui/interactive.md` (#72) | — |

## Non-coverage (state honestly)

- Does not cover `--resume <id>` distinctly (assumes the same path as `--continue`), nor `--fork-session`.
- Does not establish how much history *should* be shown — this shows **all** of it, which is the simplest rule consistent with `--continue`.
- The #149 gate (`measure-resume.py` family / a pty harness driving `--continue` and asserting the prior `You:`/`Jack:` rows render) is **to follow** and will be shown RED-first.
