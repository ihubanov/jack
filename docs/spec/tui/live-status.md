# Spec: the live status row — the verb always, numbers only after 30 s (#295/U2)

**Area:** `area::tui` · **Issue:** #295 (row U2) · **Status:** Jack design, witnessed by renderer
tests and one real-pty gate (no reference observation, no capture chain, for this row)
**Observed build:** — none. The thresholds are **relayed** from the predecessor's status row as
reported on #295 (note 14874, 2026-10-23); the reference CLI was not launched to re-measure them.
**Anchor:** every `path:line` is declared at **`9852bbce`** (`origin/main` when this page was written).
**Companion pages:** `statusline.md` (the stream-json payload — a *different* surface),
`failure-reason.md` (what the same row says when a turn does not end normally).

> Clean-room reference material. No reference source was read and no reference binary was run; every
> claim below is an observation of Jack's own renderer or its own tests.

---

## 1. One live line

While a turn is in flight the bottom row is a single line, and it opens in Jack's own voice (#319):
the accent wordmark `jack ▸ `, then the spinner frame and the turn's verb
(`crates/jack-tui/src/status.rs:515-521`).

The verb is chosen **once per turn** — `SPINNER_VERBS` is four words, selected by turn id
(`status.rs:275`, `:280`) — so the verb does not flicker mid-turn (T-32). The frame is the
operator-approved `.oOo.` dot wave (#766): `spinner_frame(elapsed_ms)` walks the five frames of
`SPINNER_FRAMES` one cell per 120 ms, each frame a constant five cells wide so the row never jitters
(`:292`).

## 2. The numbers arrive only after 30 s

A short turn's row is **the verb alone**. The elapsed clock and the token pair are added only once
`elapsed_ms >= ELAPSED_REVEAL_MS` (`status.rs:226`, `:537`), so a quick turn never flickers a clock or
a count it had no time to earn.

Past the threshold the row grows, and each piece is conditional on having something real to say:

| segment | drawn when |
|---|---|
| ` {elapsed}` | always past the threshold (`:537-541`, `fmt_elapsed` at `:655`) |
| ` · ↑ {in} / ↓ {out} tokens` | both sides reported |
| ` · ↑ {in} tokens` | only the prompt side reported |
| ` · ↓ {out} tokens` | only the completion side reported |
| ` · {interrupt hint}` | an interrupt key is bound (`:590-595`) |

**A count never reported is omitted, never drawn as `0`** (`:546-564`). This is the same rule that
keeps `↓ 0` off the row, and the reason the match is on `> 0` rather than on `Option`: a zero is
indistinguishable from "not yet known" and would be a fabricated number.

The count is the provider's own completion accounting for the turn's current model call, forwarded
`TurnObserver::usage` → `UiEvent::UsageUpdated` (`crates/jack-cli/src/interactive.rs:3637`) and
consumed at `crates/jack-tui/src/tui.rs:6744-6765`, where a completion-count increase also counts as a
new token for the stall cue below.

## 3. The stall cue is a colour, not a word

The verb and the frame turn **red** together after `STALL_AFTER_MS` of silence
(`status.rs:229`, `is_stalled` at `:265`). Before the first token the silence is measured from the
turn's start (`last_token_at_ms.unwrap_or(0)`), so a turn that never streams goes red on the same
clock (`:266`).

One documented exception: **a running tool call is a reason for silence** (#437), so while a tool is
in flight the row stays live for that call's whole duration rather than reddening mid-call.

## 4. Elapsed is recomputed every draw

`elapsed_ms` is refreshed on every redraw (`tui.rs:4922`) from one clock (`turn_elapsed_ms` at
`:1630`), so the elapsed cell and anything derived from it cannot disagree. The context-used
percentage is derived once per usage frame from this call's prompt size and the declared window
(`context_used_pct` at `:1664`), computed **before** the `working` lock is taken so the two mutexes are
never held together (`:6749-6751`).

## 5. What is graded, and where

**Two seams.** The rules themselves are graded at the renderer seam, in
`crates/jack-tui/src/status.rs`:

- `working_row_is_the_verb_alone_before_thirty_seconds` (`:880`)
- `working_row_adds_elapsed_and_tokens_after_thirty_seconds` (`:904`)
- `working_row_turns_the_verb_red_after_three_seconds_of_silence` (`:964`)
- `working_row_carries_the_interrupt_hint` (`:1005`)
- `working_row_draws_no_token_count_before_usage` (`:1060`) — the omission rule of §2
- `working_row_names_the_subagent_and_its_tool_count` (`:1030`)
- `working_row_paints_the_context_percentage_only_when_known` (`:1126`)

And **one half of the reveal rule drawn by the shipped binary**, at the real-pty seam:
`gate21_a_hung_turn_is_interruptible_and_the_composer_keeps_accepting_input`
(`crates/jack-cli/tests/tui_pty.rs:3802`) carries a `#295/U2` witness at `:3907`. The turn it drives
provably never answers, so the grid is a LIVE running frame (the settled row a capture chain can
reach is exactly what it avoids), and it grades the **negative** half — while the turn is young the
row carries the verb and no `<elapsed>` / `<tokens>` suffix. The `assert!`s are at `:3896-3905`.

Two limits on that gate, so it is not read as more than it is. It is **time-safe by measurement, not
assertion**: if more than `ELAPSED_REVEAL_MS` passed before the row was read, the suffix would be
*correctly* present, so the test records an explicit `295-U2: PARTIAL` witness and asserts only the
always-true half rather than letting an expired measurement read as a passed rule (`:3912-3919`).
And it cannot grade the **positive** half — the row actually gaining the numbers after 30 s — because
that would need a turn held open past the reveal.

## 6. Non-coverage

1. **The thresholds are relayed, not measured.** `ELAPSED_REVEAL_MS` (30 s) and `STALL_AFTER_MS`
   (3 s) come from the predecessor's status row as relayed on #295 note 14874; neither has been
   re-measured against a live reference. They are pinned because the dogfood report asked for the
   behaviour, not because a reference run proved the numbers.
2. **The stall cue cannot be witnessed on a terminal capture.** It is a colour change, and a pty grid
   is monochrome — the words are identical whether the row is live or stalled. Only the drawn
   `TestBackend` frame grades this half.
3. **No capture chain exists for this row.** There is no `conformance/fixtures/tui/capture-160x40-u2/`
   entry: the harness serves a fixed successful reply and every capture settles before snapshotting, so
   a recorded grid could only ever show the settled row, never the in-flight one this row is about.
4. **No compile or test run was performed on this host (#412).** The test names above are the
   specification; their CI status is the evidence, not a local `cargo test`.
