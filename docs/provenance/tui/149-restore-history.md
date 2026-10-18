# Provenance — tui — #149 a restored session renders its history

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | A restored session (`--continue`/`--resume`) renders its prior turns into the transcript, not an empty one. Before: `interactive.rs` loaded `session.history()` into the model `history` but only ever emitted **new** turn messages, so `TuiUi`'s transcript started empty. The fix renders the loaded history through the same `emit_messages` a live turn uses (so restored turns carry the #145 `You:`/`Jack:` attribution). | **Observed** from the #149 measurement (split out of #145 item 6): `--continue` **did** resume (one `.jsonl`, same session id) but the startup frame was an **empty transcript** — the session is loaded and simply not drawn. The reference's rendered restored-session was **not** observed (non-coverage). The *how much history* rule (all vs a tail) and the reuse of #145 attribution are **Jack's own** | `docs/spec/tui/interactive.md` (#72) | — |

## Non-coverage (state honestly)

- `--resume <id>` is assumed to share the `--continue` path; it is now gated separately
  (`gate31`) so a future re-split of the two paths is caught. `--fork-session` is not covered.
- Does not establish how much history *should* be shown — this shows **all** of it, which is the simplest rule consistent with `--continue`.
- The #149 gates are `crates/jack-cli/tests/tui_pty.rs::gate18_a_continued_session_renders_its_history`
  (`--continue`) and `::gate31_a_resumed_session_renders_its_history` (`--resume <id>`) — both real
  pty, asserting the restored `you ▸`/`jack ▸` rows render.
