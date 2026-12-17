# Provenance — tui — #495 the trust dialog refused on a non-key event

`crates/jack-cli/src/interactive.rs`: the workspace-trust key loop folded EVERY event that was not a
`key` into the same arm as a read failure — `Ok(_) | Err(_) => break false` — so a `focus`,
`resize`, `mouse` or `paste` event answered **no** for the operator. Under a terminal multiplexer
those events land at launch, in the same instant Jack takes the screen, so the question was never
read: the session left the alternate screen and printed the fail-closed refusal
("… is not recorded as trusted") instead of asking.

Observed on `origin/main` and reproduced in a pty gate: `gate925_a_non_key_event_does_not_answer_the_trust_dialog_and_y_trusts`
sends `ESC[I` (focus gain), `ESC[O` (focus loss), an SGR mouse press/release and a real `SIGWINCH`,
then asserts the question is STILL open and no refusal was written; a `y` after them must trust the
workspace and leave the record on disk in the gate's own `JACK_CONFIG_DIR`.

The operator also required the trust screen to greet with the approved `#839` wordmark and no older
art. The wordmark is drawn from `irc::wordmark()` — the same source the `irc` splash uses, so the
two cannot diverge — and the retired `banner-jack.ans` art is absent: its `░▒▓` shade family appears
nowhere in the approved wordmark, so a shade cell on the trust frame is the old art's fingerprint.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | The workspace-trust dialog keeps asking through non-key terminal events (focus gain/loss, SGR mouse, SIGWINCH); only `Esc`/`n`/`q` refuse and `Enter`/`y` accept, and a read error still fails closed. The dialog body carries the approved `#839` wordmark from `irc::wordmark()` and none of the retired `░▒▓` banner art | pty gate `gate925_…` on the shipped binary: red on `origin/main` (the dialog closes and the refusal is printed), green with the fix; `EXPECTED_GATES` bumped to 192 in the same change | `docs/spec/tui/interactive.md` §2 | — |
