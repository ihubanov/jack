# #531 — Jack reports its agent lifecycle state to herdr

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-10 | Jack reports `working` on turn start, `blocked` (with the pending permission/question in `--message`) the instant an interactive dialog opens, `working` again when the dialog is answered, `idle` at turn end, and `unknown` on exit. Identity is reported once at launch as `--source jack --agent jack --agent-session-id <session>`; every state call carries `--agent-session-id` and a strictly increasing `--seq` seeded from the wall clock. Transport is the documented CLI (`herdr pane report-agent` / `report-agent-session`), on one background worker that swallows every error. | The gap, observed: `herdr agent list` on the operator's spaces showed only claude panes, and a Jack lane that sat on a question dialog for ~1h45m drew no red dot, while `herdr agent explain` on a claude pane shows its state is *detected* from screen rules (`live_prompt_box`, manifest `remote/claude.toml`) rather than reported. The interface is `herdr pane report-agent --help` (states `idle|working|blocked|unknown`, `--message`, `--seq`, `--agent-session-id`) and `herdr pane report-agent-session --help`; `blocked` is the waiting-on-user state. Jack's own tests grade the mapping and a fake-herdr call log. | — (Jack-design; adjacent surface `docs/spec/herdr/pane-registration.md`) | `crates/jack-herdr/src/state.rs` unit + fake-herdr tests |

**NOT measured (this cut):** the round-trip witness against a live herdr — one `herdr agent list`
showing a Jack pane, and a red dot while a question dialog is open. The fake-herdr call log is not
that witness. Design deviation made explicit: a dialog *answer* reports `working` (the turn is
still live); only the turn's own end reports `idle`. Both clear `blocked`, which is the only state
that draws the dot.
