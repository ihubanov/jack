#!/usr/bin/env python3
"""TUI parity gate (#133): drive a command through a real PTY on a scripted keystroke
sequence and diff its rendered grid, step by step, against another command's.

The defect this exists to catch: M5 closed green while Jack's TUI could not echo a
keystroke, because the suite compared Jack to a spec written from *partial* observation —
never to the thing Jack reimplements. `capture_tui.py` (#72) already allocates a PTY and
sets the window size, but it was only ever pointed at the REFERENCE. This gate points the
same mechanics at Jack and diffs the two rendered grids.

    tui_parity_gate.py --ref CMD --jack CMD [--script FILE] [--outdir DIR]
    tui_parity_gate.py --baseline DIR --jack CMD [--script FILE] [--outdir DIR]
    tui_parity_gate.py --record DIR --jack CMD [--script FILE]     # oracle -> baseline
    tui_parity_gate.py --diff BEFORE_DIR AFTER_DIR                 # two captures, step by step
    tui_parity_gate.py --self-test

`--debug-sink PATH` (#662) is INSTRUMENTATION, not a capture input: it appends
`--debug-file PATH` to the Jack argv (Jack's own `--debug` sink, `crates/jack-cli/src/main.rs`),
then prints the `jack-worker-pool:` lines the sink captured, each with the gap to the line before
it, so a fixed ~30 s wait can be PLACED at the seam that spends it rather than guessed at. It is
valid only with `--record`, it never reaches the reference side, and it changes no wait, bound, cap
or assertion — the only thing it can do to a run is print.

`--settle S` is the quiet window (no new bytes) that counts as settled (default 0.6 s).
`--settle-backed S` (#662 step 2) is the SHORTER window (default 0.25 s) used only where a
STATE-BASED wait has just run on the same bytes and was MET — `paint` (`banner`), `type`
(`echo`), `submit` (`turn_reply` + `turn_idle`), `ctrl-c` (the guard row or the exit). There the
window is a belt over a frame whose content is already decided. `key` and `fold` keep the full
floor: nothing reads those bytes before the snapshot, so the window IS the guarantee and its job
is time-to-first-paint. A state wait that expired UNMET has vouched for nothing, so it also takes
the full floor. `--settle-backed 0` disables the split entirely (previous behaviour everywhere),
which is how a bisect proves the split — and only the split — moved a capture. The split applies
to the UUT only; the REFERENCE oracle always keeps the full floor, so its frame can never be
snapshotted mid-repaint and reported as a divergence the product does not have.

`--mock-delay S` (#662 step 2) serves MODEL calls S seconds late (health probes answer at once),
which is the deterministic NEGATIVE CONTROL for the shorter window: with `--turn-wait` below the
delay the required `turn_reply` wait provably cannot be met, so the run must fail loudly and
write no manifest instead of quietly snapshotting the pre-reply frame. Default 0.0, so every
existing scenario serves its bytes at exactly the same moment as before.

`--cols N --rows N` set the PTY window (default 120x40, the parity oracle's window). The #295
**capture** is `--record DIR --jack BIN --cols 160 --rows 40`: it runs the same script, the same
PTY mechanics and the same seeded HOME/scratch `JACK_CONFIG_DIR` as the 120x40 oracle, writes
the script's normalised grids plus a `manifest.json` into DIR, and compares nothing. Beside each
normalised `<step>.txt` it also writes `<step>.raw.txt`, the pyte display VERBATIM (normalisation
is lossy by design, so only the raw grid can witness layout); `--diff` reads steps by manifest
name and therefore ignores the sidecars in both directions. `--diff`
then reports, step by step, WHICH rows differ between two captures (a #295 slice's "before" is
the previous merged capture at the same window). Capture and diff never touch the 120x40
oracle or `conformance/fixtures/tui/parity/`: re-recording that baseline would invalidate its
own PASS control.

A capture that must SHOW A TOOL RESULT (#295/U6) adds `--mock-tool Read`: the mock gateway then
answers the FIRST model call with a `tool_use` for `Read` of `long-tool-result.json` — a one-line
JSON the gate writes into the clean fixture repo — and every later call with the end-turn text.
The flag is default-OFF, so the 120x40 oracle and the existing 160x40 chain are untouched; it is
valid only with `--record` and is recorded in the manifest, because a capture that rendered a tool
row must never be compared against one that had no tool turn. See
`conformance/tools/tui_parity_tool_result_script.txt` for the matching keystroke script.

A capture that must SHOW A FOLDED ANSWER (#295/U8) adds `--mock-reply long`: the mock gateway then
answers every model call with a FIXED long assistant reply, `MOCK_REPLY_LONG`, one plain-text
paragraph wider than `ROW_WRAP` (96 columns, `crates/jack-tui/src/tool_render.rs`) so the renderer
must fold it into several rows, each prefixed with the answer's own gutter. The words matter only
as a constant: nothing about a model is involved, so two captures of the same binary are
byte-identical. The default reply (`PARITYOK`, 8 characters) cannot fold at any window, which is
why the greeting capture chain cannot witness U8 at all. Like `--mock-tool` this flag is
default-OFF, valid only with `--record`, and recorded in the manifest (`mock_reply`); `--diff`
refuses a pair whose scenarios differ, because a folded-answer capture must never be compared
against an eight-character one. See `conformance/tools/tui_parity_long_reply_script.txt`.

A capture that must SHOW THE NEWLINE INDENT (#295/U8) adds `--mock-reply lines` instead: the mock
serves `MOCK_REPLY_LINES`, several SHORT lines separated by real newlines in the message text, each
well inside `ROW_WRAP`. The long reply above cannot stand in for it, because its rows after the
first are BUDGET FOLD continuations and it carries no interior newline by construction, so a grid of
it is structurally silent about how the renderer treats the message's own line breaks. The two
names are separate scenarios on the same axis, and `--diff` refuses to pair them with each other or
with the default turn.

A capture that must SHOW STREAMED REASONING (#295/U1) adds `--mock-thinking`: the mock streams a
`thinking_delta` block (`MOCK_THINKING`) in front of the ordinary answer. Every other scenario here
answers with a bare `text_delta`, and Jack's reasoning block is fed ONLY by `thinking_delta`
(`crates/jack-provider/src/wire.rs:450-452`), so no capture recorded with them can witness U1 at
all, however the renderer behaves — the axis did not exist until this flag did. It is a boolean,
default-OFF, valid only with `--record`, and recorded in the manifest (`mock_thinking`), so `--diff`
refuses to pair a reasoning capture with a text-only one.

A capture that must SHOW A FAILED TURN (#295/U3) adds `--mock-fault`: every model call is answered
with `MOCK_FAULT_CODE` (400) and a JSON error body instead of an SSE turn, so the turn ends in the
provider arm rather than in an answer. Every other scenario here answers `200`, which is why no
capture recorded with them can witness U3's reason reaching the status row: a fixed successful reply
has no reason to show. 400 and not the 504 `gate58` uses, because `is_transient_error`
(`crates/jack-core/src/agent.rs`) retries only 502/503/504 and connection-level cuts — a 400 fails
the turn on the FIRST call, so a capture is fast and its grid is deterministic rather than carrying
whatever attempt count the ladder happened to reach. Default-OFF, valid only with `--record`, and
recorded in the manifest (`mock_fault`), so `--diff` refuses to pair a failed-turn capture with one
that succeeded.

A capture that must SHOW A PALETTE (#319 slice 4) adds `--theme dark|light`: the driven binary is
started with `JACK_THEME` set to that table, so the same script paints the dark or the light
speaker colours. #319 requires the look to "stay readable on dark *and* light; test both", and
without the axis no capture could carry a light frame — the colour rule (`check_speaker_colour`)
could only ever grade the dark table, which is what it said about itself until this slice. Valid
only with `--record` and recorded in the manifest (`theme`, absent meaning dark, the operator's
default), so `--diff` refuses to pair a dark capture with a light one: every coloured cell differs,
and the pair would report a palette as a layout defect.

Two oracle forms: a LIVE reference (`--ref`, flaky at startup, retried) or RECORDED reference grids
(`--baseline`, the stable form used in CI: `conformance/fixtures/tui/parity`). Take the baseline
with `--record DIR --jack <reference>` — the recorded grids are normalised at write time.

Scope vs `crates/jack-cli/tests/tui_pty.rs` (#132/#230): that in-tree test asserts JACK-ONLY
byte/grid properties (echo, alternate screen in/out, no erase residue, no `EndTurn` leak,
Ctrl-C exit, tty ECHO/ICANON restored, reply rendered) with its own mock gateway. This gate
is COMPLEMENTARY and does not duplicate those: it asserts Jack's rendered grid EQUALS the
REFERENCE binary's grid for the same script — a cross-implementation parity claim the in-tree
test cannot make.

What is compared: for each step of the script (paint, type, submit, key, Ctrl-C) the pyte screen
grid is snapshotted, NORMALISED, and compared line-for-line. `key ctrl-<letter>` presses ONE key
and snapshots the frame it paints — the step the #295 U6 fold (`ctrl-o`) and U7 task list
(`ctrl-t`) need, since neither is reachable by typing. `ctrl-c` stays its own step because it
waits for the process to EXIT, which is a different contract. Timing, cursor parking, the
version string, session ids and JS stack noise differ legitimately and are masked; **what
the screen contains after each keystroke must not**. A step whose grid is empty on one side
is a divergence, never a skip (the empty-vs-broken trap). The gate also starts a deterministic
mock gateway for the `submit` turn, but the local reference IGNORES it (measured: 0 requests, a
live-model greeting) because its own configured endpoint wins — the turn is live model output.
So post-submit frames are not grid-compared: they are reduced to their STABLE STRUCTURE (the
typed prompt appears in the transcript, the composer is cleared) and that projection must match.
Measured: without it, two reference runs of the same script produced different reply lengths,
tool rows and spinner rows — reference-vs-reference was not comparable.

Declared non-comparison, measured on both sides: (1) the startup BANNER — the reference opens
with a framed welcome box (wordmark, logo, tips, model card), Jack with a one-line identity
header and rule; (2) the composer HINT/status row — `? for shortcuts … ● high ·` against
`↑↓ scroll · / cmds · ⇥ complete · ^C cancel · ^D exit`. Both are product copy, not the
interactive grid, and matching them would mean cloning the other product's wordmark and
keymap text, so each collapses to one marker (`<BANNER>`, `<HINTS>`) and the marker ROW is then
dropped from both sides before the line-by-line compare: the presence of a banner is not a
property of the implementation either — measured, the SAME reference binary renders its welcome
box on the first run per `HOME` and not on later ones, so comparing it compares the caller's home
directory (this is how the recorded baseline first broke its own PASS control). Everything
between them — turn history, the composer and the keys echoed into it — IS compared. The
reference also pads the prompt with NBSP instead of a space; that is a rendering artifact and
normalises to a space.

One more field is masked INSIDE compared rows, narrowed to the speaker only: the OPERATOR's nick
on a toxic/`irc` transcript row (`[hh:mm] <nick> text`). It is live HOST IDENTITY — `ui.nick`, else
the OS username, else the fallback `operator` — and neither is seeded, so a committed grid carries
the RECORDING host's login while a runner renders its own. The handle is masked to `<n>` (the row,
its columns and its text still compare); Jack's OWN nick is a product constant and stays literal,
so the two speakers are still told apart.

Non-coverage: a grid diff proves the two commands emit the same screen for THIS scripted
input at ONE window size. It does not cover resize, scrollback, wide/CJK characters, or any
key sequence not in the script.

The child inherits the caller's environment (only TERM, the mock endpoint and model/token are
overridden), so the reference wrapper can find its runtime. Export CLAUDE_LOCAL_NO_AUTO_UPDATE=1
before running, or the oracle wrapper will try to rebuild itself on launch.

Exit: 0 all steps equal; 1 a step diverged; 2 usage/precondition error (never a vacuous pass).
"""

import contextlib
import datetime
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

DEFAULT_COLS, DEFAULT_ROWS = 120, 40   # the parity oracle's window; `--cols/--rows` override it
DEFAULT_SETTLE = 0.6      # seconds of QUIET (no new bytes) that counts as settled
# #662 step 2: the settle is TWO windows, because it does two different jobs.
#
# `settle_backed` is used where a STATE-BASED wait has just run on the same bytes — `paint`
# (`ready`, `banner`), `type` (`echo`), `submit` (`turn_reply`, `turn_idle`) and `ctrl-c`
# (the guard row or the exit). There the settle is a BELT: the predicate has already proved the
# frame is the one we mean to snapshot, so the quiet window only has to cover the trailing repaint
# of a frame whose content is decided. Measured (note 34734, 14 scenarios on the Jetson): a 0.25 s
# window left every normalised step IDENTICAL to the 0.6 s runs, and the largest intra-response
# byte gap ever observed is 0.1930 s (`submit`, load average 17-40) — so 0.25 s still clears the
# worst real gap by 57 ms.
#
# `DEFAULT_SETTLE` (0.6 s, UNCHANGED) is used where the settle is the ONLY wait — the `key` and
# `fold` steps. Neither echoes into the composer, so nothing there reads the new bytes before the
# snapshot: the window is the entire guarantee, and its job is to cover time-to-FIRST-PAINT, not a
# byte gap. Measured write->first-byte under load reached 1.5259 s on `ctrl-c` and 1.0810 s on
# `submit`; with no measured key/fold first-paint distribution, lowering those two would trade a
# reliable gate for an intermittent one — the exact failure this harness spent a day removing.
#
# The keys are asserted below in `--self-test`, so this split cannot be quietly collapsed back
# into one number without an arm going red.
DEFAULT_SETTLE_BACKED = 0.25   # settle that follows a state-based wait on the same bytes

# Which settle sites may take the reduced window. Kept as DATA beside the values so `--self-test`
# can prove the split covers every step kind `parse_script` accepts and that no step quietly moves
# sides. `wait` has no settle at all — it pumps a fixed duration — and is neither list.
SETTLE_AFTER_STATE = ("paint", "type", "submit", "ctrl-c")
SETTLE_ALONE = ("key", "fold")


def settle_window(step_kind, settle, settle_backed=None, state_met=True):
    """The quiet window, in seconds, for the settle that follows a `step_kind` step.

    #662 step 2: TWO windows, because the settle does two different jobs.

    Where a STATE-BASED wait has just run on the same bytes AND WAS MET — `paint` (`ready`,
    `banner`), `type` (`echo`), `submit` (`turn_reply`, `turn_idle`), `ctrl-c` (the guard row or
    the exit) — the settle is a BELT over a frame whose content is already decided, so it only has
    to cover a trailing repaint. The worst intra-response byte gap ever measured is 0.1930 s
    (`submit`, load average 17-40), and a 0.25 s window left all 14 measured scenarios' normalised
    steps IDENTICAL to the 0.6 s runs (note 34734, Jetson).

    Where the settle is the ONLY wait — `key` and `fold`, neither of which echoes into the
    composer — its job is time-to-FIRST-PAINT, not a byte gap. Measured write->first-byte under
    load reached 1.5259 s, and there is no measured key/fold first-paint distribution at all, so
    those two keep the full `settle` floor. Lowering them would trade a reliable gate for an
    intermittent one.

    `state_met` is the other half of the same argument, and it is not decoration: if the state
    wait that preceded this settle EXPIRED UNMET, nothing has vouched for the frame — the step is
    exactly the unsettled-screen case the quiet floor exists for — so it takes the full window.
    A reduced window after a timed-out wait would snapshot a mid-redraw frame, which is the one
    thing this harness must never do.

    `settle_backed is None` means "no split configured": every kind gets the full window, which is
    what keeps synthetic callers and any side not yet measured on its exact previous behaviour.
    """
    if settle_backed is not None and state_met and step_kind in SETTLE_AFTER_STATE:
        return settle_backed
    return settle


DEFAULT_READY = 25.0      # seconds to wait for the composer before snapshotting "paint"
DEFAULT_EXIT = 8.0        # seconds to wait for the process to exit after Ctrl-C
# #662: the gap between the two presses of the confirming PAIR, in seconds. Jack's double-press
# window is `CTRL_C_EXIT_WINDOW` = 800 ms measured from the PREVIOUS press, and the clock started
# when the harness sent the first Ctrl-C — before the guard could paint. The settle + snapshot +
# attribute sweep in the `ctrl-c` step already spend ~0.71 s of that 800 ms, so ONE confirming press
# lands outside the window, counts as a fresh first press and exits nothing (job 271494's u8-words
# `capture-b`; its sibling exited in 0.02 s with ~80 ms of headroom). A pair closes the gap instead
# of racing it: press A is a double-press if it lands inside, and RE-ARMS the window if it lands
# outside; press B, this far after A, is then always a double-press. 0.25 s leaves ample margin
# below 800 ms while staying far above scheduling jitter. Pinned by self-test arms on both sides.
CONFIRM_GAP = 0.25
# Jack's own window, mirrored for those arms. If the product ever changes it, the arms fail and say
# so — they must not silently track a value this harness has stopped satisfying.
CTRL_C_EXIT_WINDOW = 0.800
DEFAULT_TURN = 20.0       # seconds to wait for the submitted turn to complete
ECHO_WAIT = 5.0           # seconds to wait for typed keystrokes to be echoed into the composer
# A deterministic mock gateway reply: the transcript text both sides render after `submit`, so the
# post-turn grid is stable. Without it the in-flight turn state (`· esc to interrupt`, spinner) is
# timing-dependent and even reference-vs-reference diverges.
MOCK_REPLY = "PARITYOK"

# `crate::tool_render::ROW_WRAP`, mirrored. The answer fold and the tool-row fold break at this same
# content budget, which is what lets one reply be shaped like a tool block. The gate needs the number
# only to prove its long-reply scenario is long ENOUGH to fold; the fold itself is the renderer's.
ROW_WRAP = 96

# The #295/U8 LONG reply: one plain-text paragraph, fixed, wider than `ROW_WRAP` so the renderer
# must fold it. This is what makes the answer fold WITNESSABLE from a pty grid at all. The default
# reply above is 8 characters and can never exceed a 96-column budget, so a capture recorded with
# it is structurally silent about U8 no matter what the renderer does.
#
# Constraints on the text, and why each is load-bearing:
#   * PLAIN TEXT: no `**`, no backtick, no `#`/`- `/`|`/`> ` lead, no `](`. `has_markdown_syntax`
#     (crates/jack-tui/src/tui.rs) would take the general path otherwise and the fast path is what
#     produces exactly one logical row per paragraph, which is the row the fold then shapes.
#   * NO interior newline, so the fold (not the message's own line breaks) is what makes the
#     second row. `docs/provenance/tui/295-u8-answer.md` covers the newline indent; this covers the
#     budget fold, and the two must not be confused in one capture.
#   * `PARITYOK` stays the FIRST TOKEN, so a reader of the grid can see at a glance that the mock
#     still answered and that the long text is its continuation rather than a tool row.
#   * 211 CHARACTERS. At the 96-column budget that is three rendered rows (96 + 96 + 19), so the
#     grid shows a first row AND at least two continuations; a fold that only produced one
#     continuation could pass a two-row assertion by accident.
MOCK_REPLY_LONG = (
    "PARITYOK. A long answer is folded at the same row budget a tool result keeps, so one answer "
    "row becomes several rows, and each continuation row opens with the answer gutter rather than "
    "restarting at column zero."
)
# The #295/U8 NEWLINE reply: several SHORT lines, each well inside `ROW_WRAP`, separated by real
# newlines in the message text. `MOCK_REPLY_LONG` above cannot witness the newline indent for the
# same reason it exists to witness the fold: it is ONE paragraph with no interior newline, so every
# row after the first is a BUDGET FOLD continuation, and a grid of it says nothing about how the
# renderer treats the message's own line breaks. `docs/provenance/tui/295-u8-answer.md` pins the
# newline indent and recorded `capture: DEFERRED` for exactly this gap.
#
# Constraints on the text, and why each is load-bearing:
#   * EVERY LINE IS SHORT (see `MOCK_REPLY_LINE_MAX`): the point is that a second row appears
#     WITHOUT the budget fold having produced it. A long line here would make the capture
#     indistinguishable from `MOCK_REPLY_LONG`'s and the two scenarios would prove the same thing.
#   * ONE SENTINEL TOKEN PER LINE (`PARITYOK`, `SECONDROW`, `THIRDROW`): a reader of the grid, and
#     the CI witness, can assert that each logical line of ONE message occupies its own row under
#     the answer gutter. `PARITYOK` leads so the `submit` settle detector — which waits for that
#     token — keeps working unchanged.
#   * PLAIN TEXT, for the same `has_markdown_syntax` reason as the long reply above.
MOCK_REPLY_LINES = "PARITYOK.\nSECONDROW.\nTHIRDROW."
# The longest line the newline reply may carry. Strictly less than `ROW_WRAP`, so no line can fold
# and every row after the first is attributable to a newline rather than to the budget.
MOCK_REPLY_LINE_MAX = 24
# The one accepted `--mock-reply` value. A free-text reply would be a second place to drift, and the
# capture's determinism precondition depends on this being a constant, not a caller argument.
MOCK_REPLY_LONG_NAME = "long"
# The second accepted value: the NEWLINE scenario (#295/U8). Two names, not a free-text reply, for
# the same drift reason.
MOCK_REPLY_LINES_NAME = "lines"
# The third accepted value: the MARKDOWN scenario (#295/U8). Both replies above are deliberately
# marker-free, so `has_markdown_syntax` answers "no" for them and `render_markdown_cached` takes its
# plain-text fast path, drawing every line exactly as it arrived. That makes every committed answer
# grid structurally silent about what the GENERAL path does to a marker — and the two transformations
# that separate the paths are both OBSERVABLE in a grid: a heading loses its hashes
# (`crates/jack-tui/src/tui.rs:6274-6282`) and a list item's `- ` becomes a bullet glyph (`:5995-5998`).
# A grid showing the marker verbatim therefore proves the fast path ran, which is the defect this
# scenario exists to name. `docs/provenance/tui/295-u8-answer.md`, `295-u8-capture.md` and
# `295-u8-newline-capture.md` each list markdown-styled answers as the remaining uncovered shape.
#
# Constraints, and why each is load-bearing:
#   * `PARITYOK` LEADS: the `submit` settle detector waits for that token, so every reply this gate
#     serves must open with it or no capture ever settles.
#   * ONE MARKER OF EACH OBSERVABLE KIND: a `##` heading (marker dropped, text kept) and a `- ` list
#     item (marker replaced by a bullet). Both draw text that DIFFERS from the message text, so the
#     grid can tell the general path from the fast path.
#   * NO BLANK INTERIOR LINE: a paragraph break draws as a bar with no text and is a third shape,
#     deliberately out of scope (see `295-u8-newline-capture.md`).
#   * NO LINE REACHES `ROW_WRAP`: no row may be produced by the budget fold, or this capture would
#     re-prove the long-reply scenario instead of saying anything about styling.
MOCK_REPLY_MARKED = "PARITYOK.\n## MARKHEAD\n- MARKBULLET"
# The third accepted `--mock-reply` value, alongside "long" and "lines".
MOCK_REPLY_MARKED_NAME = "marked"
# The heading text and the list-item text. Read by both the rule and the self-test rather than
# re-spelled, so neither can drift from the text the mock serves; the scenario arms below assert
# that both really do occur in `MOCK_REPLY_MARKED`.
MOCK_MARK_HEADING = "MARKHEAD"
MOCK_MARK_BULLET = "MARKBULLET"
# The bullet glyph the renderer synthesises in place of a `- ` marker.
MOCK_MARK_BULLET_GLYPH = "\u2022"
# The fourth accepted value: the FENCED-CODE scenario (#295/U8). A fence is the remaining marker
# whose transformation survives into a monochrome grid, and it differs from the heading and the list
# item in kind: those two rewrite the MARKER and draw the text in place, whereas a fence DROPS both
# markers entirely, SUPPRESSES the inline rules over its body, and draws each body line behind
# `CODE_INDENT` (`crates/jack-tui/src/tui.rs:102`, `:6311-6318`, arm at `:5927-5946`). That indent is
# the observable: an unindented body under a drawn ``` is the fast path having treated the fence as
# three prose lines.
#
# Constraints, and why each is load-bearing:
#   * A PLAIN FENCE, WITH NO LANGUAGE: `code_line` syntax-highlights a language-named fence
#     (`:6319-6331`), and a pty grid carries no colour, so a highlighted body would be judged on
#     geometry alone while claiming to witness highlighting. A langless fence takes the single-span
#     branch (`:6312-6317`) and is honestly monochrome.
#   * THE BODY CARRIES NO MARKDOWN MARKER ITSELF: a fence body is drawn VERBATIM, so a `#` or `- `
#     inside it would also exercise the inline suppression. That is a distinct claim, kept out so
#     this scenario cannot pass for the wrong reason.
#   * THE BODY TEXT IS ONE UNIQUE TOKEN (`FENCEBODY`): the rule looks for it, and it must not occur
#     in the lead line or it could be satisfied by the wrong row.
#   * NO LINE REACHES `ROW_WRAP`, so no row comes from the budget fold.
MOCK_REPLY_FENCE = "PARITYOK.\n```\nFENCEBODY\n```"
# The fourth accepted `--mock-reply` value, alongside "long", "lines" and "marked".
MOCK_REPLY_FENCE_NAME = "fence"
# The token the fence body carries and the rule looks for.
MOCK_FENCE_BODY = "FENCEBODY"
# The fence marker. `is_fence` recognises a line whose trimmed start is ``` (`:6292-6294`).
MOCK_FENCE_MARKER = "```"
# The indent the renderer puts in front of every fence body line, mirrored from
# `CODE_INDENT` (`crates/jack-tui/src/tui.rs:102`). The rule asserts the body is indented by exactly
# this much relative to an ordinary answer line.
MOCK_CODE_INDENT = "  "
# The fifth accepted value: the BLOCK-QUOTE scenario (#295/U8). A quote differs from every marker
# above in what it DOES to the marker: a heading drops its `##`, a list item swaps `- ` for a bullet,
# and a fence drops its ``` and indents the body -- but a quote keeps a glyph for it, drawing its own
# `│ ` lead-in in FRONT of the text (`tui.rs:6005-6013`). So the evidence is neither "marker gone"
# (heading, list) nor "text moved in" (fence): it is a marker that became a GLYPH, which is the one
# transformation a monochrome grid can see directly and none of the three sibling scenarios tests.
#
# THE HAZARD THIS SCENARIO EXISTS TO NAME: that lead-in is `│ `
# (`blockquote_text`, `tui.rs:6349-6353`), which is byte-for-byte `_ANSWER_GUTTER`. A rule that
# counted `│ ` runs, or that measured "columns past the gutter" without accounting for the lead-in
# being the same glyph, would read a quoted row as an ordinary one -- or as a fence body, since the
# column arithmetic lands on the same offset. The rule below therefore requires the LEAD-IN
# SPECIFICALLY (a second `│ ` immediately after the gutter) and never infers it from a column.
MOCK_REPLY_QUOTE = "PARITYOK.\n> QUOTEBODY"
MOCK_REPLY_QUOTE_NAME = "quote"
# The token the quoted line carries and the rule looks for. It must not occur in the lead line, or
# the rule could be satisfied by the wrong row.
MOCK_QUOTE_BODY = "QUOTEBODY"
# The glyph the renderer synthesises in place of a `> ` marker (`tui.rs:6009`), already suffixed with
# its space. Deliberately equal to `_ANSWER_GUTTER` -- that coincidence is the whole trap.
MOCK_QUOTE_LEADIN = "\u2502 "
# The seventh accepted value: the PARAGRAPH-BREAK scenario (#295/U8). This is the shape
# `docs/provenance/tui/295-u8-markdown-capture.md` names word for word under non-coverage -- "blank
# interior lines (a paragraph break renders as a bar with no text and is a third shape again)" --
# and no earlier scenario can reach it. `lines` carries one row per logical line with NO blank
# between them, so its grid is silent about a blank one; `marked` reaches the general path but its
# three lines are all text, so a blank row there would be a rendering fault rather than the shape
# under test. A paragraph break is therefore a THIRD row kind, distinct from both: a bar, and
# nothing after it.
#
# THE RENDERER IS ALREADY CORRECT HERE, which is why this scenario is a WITNESS and not a fix. Both
# render paths emit `Line::from("")` for a blank message line -- the fast path's empty arm
# (`crates/jack-tui/src/tui.rs:5911-5915`) and the general path's (`:5993-5994`) -- and
# `render_assistant` (`:2666`) prefixes EVERY row it draws, including that empty one, with
# `JACK_GUTTER` (`:78`, `"\u{2502} "`). The intent is stated in-source at `:2718-2728`: "a paragraph
# break is a bar with no text after it, not a hole in the mark". The shape exists and was
# UNWITNESSED; the capture and the rule below are the whole slice.
#
# Constraints, and why each is load-bearing:
#   * `PARITYOK` LEADS: the `submit` settle detector waits for that token, so a reply that did not
#     open with it would never settle and no capture would be written at all.
#   * EVERY LINE IS UNDER `ROW_WRAP`, so no row can come from the budget fold. That is what makes
#     the bare bar ATTRIBUTABLE to the blank message line rather than to a wrapped continuation.
#   * MARKER-FREE ON PURPOSE, so the shape cannot be explained by marker processing. A `#` or a
#     `> ` here would put this scenario on the general path for a styling reason (that is
#     `marked`'s and `quote`'s job) and leave a reader unable to say which mechanism drew the bar.
#     The two interpretive paths are covered separately by the rule's GENERAL-path self-test arm.
#   * THE BLANK LINE IS INTERIOR, not leading and not trailing: a blank at either edge draws no
#     distinguishable row (it is the mark's edge), so only an interior one witnesses the shape.
MOCK_REPLY_PARA = "PARITYOK.\n\nPARABREAK."
# The seventh accepted `--mock-reply` value, alongside "long", "lines", "marked", "fence" and
# "quote".
MOCK_REPLY_PARA_NAME = "para"
# The two sentinel tokens the paragraphs carry, read by both the rule and the self-test rather than
# re-spelled, so neither can drift from the text the mock serves. `MOCK_PARA_LEAD` is deliberately
# the reply's own first line: the rule requires a text row BEFORE the bare bar, and reading that
# expectation from the constant keeps it tied to what is actually served.
MOCK_PARA_LEAD = "PARITYOK."
MOCK_PARA_AFTER = "PARABREAK."
# The eighth accepted value: the WORD-BOUNDARY scenario (#584). Every reply above is silent about
# WHERE a fold breaks, because each stays inside one budget's worth of text or carries its own
# newlines: `long` is one paragraph under `ROW_WRAP`, `lines` breaks where the MESSAGE says, and the
# marker scenarios all stay short. So no committed grid can witness the difference between a fold
# that breaks at a word and one that cuts at whatever character the column budget reached — the
# reported defect (`infere/nce`, `returne/d`, `fro/m`).
#
# THE OBSERVABLE IS THE RECONSTRUCTION, not the row widths: concatenating the answer rows with one
# space at each join must reproduce the served message. That holds for a word fold by construction,
# and fails the moment any join lands inside a token. A rule that only measured "no row exceeds the
# budget" would pass the mid-word cut, which is the whole defect — the cut never exceeds the budget
# either. `check_word_wrap` below is the rule; its self-test arms prove it rejects a mid-word join.
#
# Constraints, and why each is load-bearing:
#   * `PARITYOK` LEADS: the `submit` settle detector waits for that token, so every reply this gate
#     serves must open with it or no capture ever settles.
#   * MARKER-FREE, so `has_markdown_syntax` answers "no" and the fast path draws the text verbatim.
#     A `#` or `- ` here would put the scenario on the general path, whose own indent/bullet rules
#     rewrite rows — and a rewritten row is not a fold, so the reconstruction would judge styling
#     instead of wrapping.
#   * LONGER THAN BOTH BUDGETS (`ROW_WRAP` = 96, and the 80-column budget = 78), so the message
#     folds at BOTH captured widths. A text that fit 96 would never wrap at 160 columns and the
#     160-chain would be a vacuous green.
#   * NO LINE REACHES A BUDGET AS A `rfind(" ")` MISS, EXCEPT WHERE FORCED: the text contains no
#     single token wider than 78, so every break is a word break and the hard-break path (a token
#     longer than the budget) is deliberately NOT exercised here — it is a separate claim, and
#     mixing the two would let a wrong hard-break pass as a word fold.
#   * THE FIXED CUT MUST LAND MID-WORD AT BOTH BUDGETS: this is the property that makes the
#     scenario discriminating rather than decorative. At budget 96 the cut offsets are 96/192/288
#     and at budget 78 they are 78/156/234/312; every one of those off-by-`budget` positions falls
#     inside a word (verified by `_words_midword_cut` in `--self-test`, which refuses to let this
#     text degenerate into a case where the old code would have LOOKED right).
MOCK_REPLY_WORDS = (
    "PARITYOK. A reading pane that cuts wherever the column runs out leaves the operator holding "
    "the tail of a word with no beginning in sight, so every row here must end on a whole word and "
    "the next must start where that word began, never in the middle of one, and the only break "
    "this rule tolerates is the one a single token wider than the pane itself forces."
)
# The eighth accepted `--mock-reply` value, alongside "long", "lines", "marked", "fence", "quote"
# and "para".
MOCK_REPLY_WORDS_NAME = "words"
# The token the word-wrap rule requires on the FIRST answer row: the same `PARITYOK` the settle
# detector waits for, so the rule cannot pass on a grid whose turn never actually answered.
MOCK_WORD_LEAD = "PARITYOK"
# The two fold budgets the captures are recorded at, mirrored from the product: `ROW_WRAP`
# (`crates/jack-tui/src/tool_render.rs:45`) for a 160-column pane, and `cols - JACK_GUTTER_WIDTH`
# (`crates/jack-tui/src/tui.rs:82`) for an 80-column one. Kept here so the CI steps and the
# self-test name the same numbers the renderer uses.
MOCK_WORD_BUDGET_WIDE = 96
MOCK_WORD_BUDGET_NARROW = 78
# Name -> the exact text served. Kept as one table so a name cannot be accepted by the CLI and then
# fail to reach the gateway, which would record a capture whose manifest claims a scenario it did
# not run.
MOCK_REPLY_BY_NAME = {
    MOCK_REPLY_LONG_NAME: MOCK_REPLY_LONG,
    MOCK_REPLY_LINES_NAME: MOCK_REPLY_LINES,
    MOCK_REPLY_MARKED_NAME: MOCK_REPLY_MARKED,
    MOCK_REPLY_FENCE_NAME: MOCK_REPLY_FENCE,
    MOCK_REPLY_QUOTE_NAME: MOCK_REPLY_QUOTE,
    MOCK_REPLY_PARA_NAME: MOCK_REPLY_PARA,
    MOCK_REPLY_WORDS_NAME: MOCK_REPLY_WORDS,
}

# The #295/U1 STREAMED-REASONING text: what the mock thinks before it answers when
# `--mock-thinking` is set. Every other scenario in this file answers with a bare `text_delta`, so
# no capture recorded with any of them can witness U1 (reasoning collapsed by default) no matter
# what the renderer does — the reasoning block is fed only by `thinking_delta` frames
# (`crates/jack-provider/src/wire.rs:450-452`), and none of them carries one. This constant is the
# frame that makes U1 captureable at all.
#
# Constraints, and why each is load-bearing:
#   * PLAIN TEXT and NO markdown lead, for the same `has_markdown_syntax` reason the replies above
#     give: the reasoning renderer must take its ordinary path, not a block path.
#   * MORE THAN ONE LINE'S WORTH (> `ROW_WRAP`): U1's claim is that reasoning is COLLAPSED rather
#     than printed inline at full length, so the text must be long enough that printing it inline
#     would visibly push the work off screen. A two-word thought could not distinguish the two.
#   * the answer that follows is the ordinary `MOCK_REPLY`, so a capture's answer row is the one
#     every other chain already pins and the only NEW shape in the grid is the reasoning row.
MOCK_THINKING = (
    "CHECKING the request against the fixture, weighing which row the operator asked about, and "
    "deciding that the answer is the short token the harness waits for rather than anything the "
    "surrounding transcript would have to be rewritten to hold."
)
# The value recorded in the manifest for `--mock-thinking`. A NAME rather than `True` so the axis
# prints like its neighbours in a `--diff` refusal (`mock-thinking mismatch None vs 'streamed'`)
# and so a future second reasoning shape can be a second name, exactly as `--mock-reply` works.
MOCK_THINKING_NAME = "streamed"

# The #295/U3 FAULT scenario: every model call is refused so the turn ends in the provider arm and
# the status row must name WHY. This is the one axis here that serves no SSE turn at all.
#
# 400 and not the 504 `gate58` uses: `is_transient_error` (`crates/jack-core/src/agent.rs:6690`)
# retries ONLY 502/503/504 and connection-level cuts, so a 504 drags the capture through the whole
# retry ladder (10 attempts, 121.5 s of backoff) and its grid would carry whatever attempt count the
# ladder happened to reach. A 400 is classified non-transient, so the turn fails on the FIRST call:
# fast, and deterministic in a way a retried failure cannot be.
#
# The body is the gateway's own JSON error shape rather than prose, because the sentence the status
# row draws is `provider: {err}` and the decoder's wording for a status line is what U3 relays. The
# text must not contain the reply token the harness settles on (`PARITYOK`) or a capture could
# satisfy its settle predicate against a FAILED turn.
MOCK_FAULT_CODE = 400
# The SENTINEL the U3 rule hands to `check_fail_reason`: a distinctive slice of the fault body's
# `message`, and the ONE phrase the rule asserts is actually DRAWN. Harness-owned for the same
# reason `PARITYOK` / `MOCK_MARK_HEADING` are — the text the mock SERVES and the text the rule
# REQUIRES are the same constant, so neither can drift from the other. The body below is built from
# this constant, so a capture whose grid draws the cause at all draws this phrase.
#
# It is deliberately DISTINCTIVE rather than a fragment of the error template (`error`, `400`,
# `invalid_request`): a rule that accepted any of those would pass on the template alone, which is
# the vacuous shape this scenario exists to refuse.
#
# IF A REAL GRID EVER SHOWS THE DECODER TRANSFORMS THIS TEXT, the correct fix is to change this
# constant to what the grid actually draws. It is NEVER correct to weaken the rule into "some error
# text appears" — the row's whole claim is that the operator reads the CAUSE, not that a cause
# exists somewhere in the buffer.
MOCK_FAULT_SENTINEL = "rejected by the parity fault scenario"
MOCK_FAULT_BODY = json.dumps({
    "type": "error",
    "error": {"type": "invalid_request_error",
              "message": "the request was " + MOCK_FAULT_SENTINEL},
}).encode()
# The value recorded in the manifest for `--mock-fault`. A NAME for the same reason
# `MOCK_THINKING_NAME` is one: it prints like its neighbours in a `--diff` refusal, and a future
# second fault shape (a dropped connection, a mid-stream cut) can be a second name.
MOCK_FAULT_NAME = "400"

# #321: the ONE set of render pins a capture applies so a frame depends on WHAT was drawn, not WHEN
# it was captured. `JACK_TUI_CLOCK` pins the `[jack] HH:MM:SSZ` header string; `JACK_TUI_ELAPSED_MS`
# pins the live turn's elapsed origin, from which the status row derives its spinner frame
# (`elapsed_ms / 120`). Both axes are required — a clock-only pin still steps the frame between two
# captures 120ms apart. The renderer honours both verbatim and ignores a malformed value, so the
# value here is the whole contract.
PINNED_RENDER_ENV = {"JACK_TUI_CLOCK": "00:00:00Z", "JACK_TUI_ELAPSED_MS": "0"}


def _render_pins_ok(pins: dict) -> bool:
    """#321: both pin axes present and non-empty. A clock-only set is NOT ok — it leaves the
    status row's frame index to capture timing, which is the half a mask cannot recover."""
    need = ("JACK_TUI_CLOCK", "JACK_TUI_ELAPSED_MS")
    return all(isinstance(pins.get(k), str) and pins[k].strip() for k in need)


# --- normalisation: mask ONLY legitimate differences ------------------------------------------
# The whole point of the gate is that these do NOT mask what the screen CONTAINS.
_VERSION = re.compile(r"v?\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.\-]+)*")
_UUID = re.compile(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b")
_HEXID = re.compile(r"\b[0-9a-fA-F]{32,}\b")
# The reference (dirty working tree) spills a Node promise rejection into the terminal; it is
# process noise, not UI, and is absent from a clean reference. DROP it (a treating-as-<NOISE>
# would leave the ref three rows taller than a side that has no such crash).
_JSERR = re.compile(r"Unhandled promise rejection|^\s+at\s+.*cli\.mjs")
# The local reference WRAPPER prints a plugin/launcher banner (`[beast-sage] …`, `[peering] …`,
# `[claude-local] …`) to stderr before the TUI takes the alternate screen. It is launcher chrome,
# not UI, and a unit under test (Jack) has no such wrapper — DROP it so row counts stay aligned
# instead of the reference being three rows taller for reasons the screen does not show.
_LAUNCHER = re.compile(r"^\[(?:beast-sage|peering|claude-local)\]")
# The working spinner's VERB is random per run ("Cogitating…", "Pondering…") — same glyph, random
# word, and it carries a trailing status ("(Checking work before concluding…… 2/4 · thinking)").
# Mask the whole line; a side with NO spinner still diverges because the row is absent.
#
# #321: a mask is not a pin, so this mask stays beside the pin rather than being replaced by it.
# `PINNED_RENDER_ENV` removes the FRAMEWORK-owned half — the elapsed frame index, which our
# renderer exposes as a knob. It cannot reach the REFERENCE-side half: that verb is model output on
# a third-party binary with no knob, so a masked row is the only way to compare the region at all.
_SPINNER = re.compile(r"^\s*[\u2731\u273b\u2733\u273d\u00b7]\s+\S+…")
# From #319 stage 2 the working status is Jack's OWN row (`jack ▸ .oOo. Thinking…`) instead of the
# reference's `✻ <Verb>…`: a lead-anchored `jack ▸ ` marker, a spinner frame, and a verb carrying
# the trailing ellipsis. It masks to the SAME `<SPINNER>` marker so the declared non-comparison
# region is identical on both sides. The elapsed pin (#321) fixes the FRAME INDEX on Jack's side
# only; the verb/status text has no counterpart on the reference, so the mask stays.
# The predicate is deliberately narrow — the spinner frame plus the trailing ellipsis — because
# `jack ▸ ` also opens ordinary reply rows, and a reply swallowed as process noise would hide a
# real content difference (the self-test's negative arm watches exactly that).
#
# #766: the frame is now the operator-approved ASCII `.oOo.` wave (status.rs), not a quadrant
# block, so the frame class is `[.oO]`. That class is still narrow — a reply row opens with a
# word, never with a leading `.`/`o`/`O` cell followed by `…` — so the reply rows the negative
# arm guards stay CONTENT.
#
# #295/U2: the row does NOT end at the ellipsis once the turn passes `ELAPSED_REVEAL_MS` (30 s,
# `crates/jack-tui/src/status.rs:226`). Past that bound the renderer appends ` <elapsed>` and then
# the in/out token pair, a `ctx N%` figure and a sub-agent clause (`status.rs:564`-`:600`), so the
# line reads `jack ▸ .oOo. Thinking… 2m03s · ↓ 12.1k tokens`. An END-ANCHORED predicate rejects that
# and the row falls through to the CONTENT path, carrying numbers that move between two captures of
# one binary — the exactly-nondeterministic grid #321's pins exist to prevent. Measured: with `\s*$`
# the three revealed forms above all miss the mask and normalise to their raw text.
#
# A live row that also carries the interrupt hint (`… · esc to interrupt`, the common case) already
# masks, because `_HINTS` is tested BEFORE this predicate and matches anywhere on the line. The gap
# is therefore the hint-less revealed row — a real state (`interrupt: None` when no key is bound,
# `status.rs:356`), not a hypothetical one. Widening is safe: the quadrant glyph plus the ellipsis
# is still required, so `jack ▸ hello world` and a reply gutter row stay CONTENT.
_SPINNER_JACK = re.compile(r"^\s*jack\s*\u25b8\s+[.oO]{5}\s*\S*\u2026(?:\s.*)?$")
# #421: the status row that marks a turn STILL RUNNING. Both products paint "esc to interrupt"
# there while a turn streams (measured: Jack's `jack ▸ .oOo. Thinking… · esc to interrupt`, job 138994
# @ 9c1deea2; the reference's working row / status bar), and an IDLE composer replaces it with the
# hint row (`↑↓ scroll …` on Jack, `? for shortcuts` on the reference). The `submit` step must
# settle on this STATE, not on a quiet window: a Ctrl-C delivered while the row is up INTERRUPTS
# the turn instead of triggering the idle first-press `[note]`, so two re-records of ONE binary
# disagreed on the `ctrl-c` frame (measured: same job, `capture` showed the note, `capture-b` did
# not, and its `submit` snapshot still carried this row).
_TURN_IN_FLIGHT = re.compile(
    r"esc to interrupt|^\s*[\u2731\u273b\u2733\u273d\u00b7]\s+\S+\u2026"
)


def turn_in_flight(grid: str) -> bool:
    """True while a turn is still running, i.e. the frame has not reached the idle composer.

    Reads the RAW grid (one line per row), never the normalised one: `_HINTS` collapses BOTH the
    in-flight row and the idle hint row to `<HINTS>`, so the normalised comparison cannot tell
    the two states apart — which is exactly why a pre-`submit` sample could look equal while the
    following Ctrl-C raced (the #421 defect).
    """
    return any(_TURN_IN_FLIGHT.search(ln) for ln in grid.split("\n"))


# #482: the outcome row this harness deterministically produces. The fixture closes the judge
# (`JACK_JUDGE_URL` -> a dead port) and the §10.2 gate is on by default, so every Jack turn ends
# `TurnOutcome::StopGatePrevented` with this exact status sentence (crates/jack-core/src/stop.rs).
# It matters to the SETTLE, not to parity: `TurnSettled` clears the live row as soon as the core
# loop stops, but the caller paints this label only with `TurnFinished`, which follows the
# synchronous §13 memory write. That write is unbounded, the frame in between is silent, and it
# renders as the IDLE HINTS — so a `quiet()` window could snapshot the gap. Two recordings of ONE
# binary then differed at exactly this row (job 167351: `capture` had the label, `capture-b` the
# hint bar). Wait for the SETTLED OUTCOME ROW before snapshotting `submit`.
_STOP_GATE_PREVENTED = "the turn was ended by the verification gate (it blocked the turn twice)"

# #662: ONE Ctrl-C does not quit Jack — it arms a confirm guard and paints this row. That row is
# what the `ctrl-c` step is FOR (it is in every committed capture), so the step must witness it and
# then press again to get a real exit. The reference oracle exits on the first press, which is why
# the script's header says "the reference EXITS on it" — true of the oracle, never of Jack. Waiting
# out `exit_wait` for an exit the first press cannot produce cost 8.0 s in all 30 sessions of job
# 270741 and asserted nothing (`ref_exited` is None against a baseline, so the mismatch was never
# even compared).
_CTRL_C_GUARD = re.compile(r"Press Ctrl-C again to exit")


class CtrlCExitFailed(Exception):
    """#662: the confirm guard was on screen, the second Ctrl-C was delivered, and the process
    still did not end. That is a checked result, not a tolerance: it fails the job."""


class UnmetRequiredWait(Exception):
    """#662 Option 1: a wait the capture CANNOT proceed without expired.

    Every wait now declares itself at its call site. A wait whose predicate must become true for
    the snapshot to be of a rendered frame is REQUIRED, and its expiry fails the job naming the
    wait, its cap and the predicate it wanted. A wait that only improves the odds (a live reference
    turn may never idle; a side may paint no banner) stays BEST-EFFORT and prints as `!TOLERATED`.

    Before this, every expiry was silent. Job 271238's u7 sessions spent 20.0 s on `turn_reply`,
    10.2 s on `turn_idle` and 8.0 s on `ctrl_c_guard` — 38 s each — and then snapshotted a turn
    still in flight as if it were settled. The bound was doing nothing but spending time and
    hiding a wrong capture; that is the defect this class removes.
    """


def require_exit_after_confirm(exited, exit_wait):
    """Enforce Jack's two-press exit contract once the guard has been witnessed.

    Only called when the confirm guard actually painted, so a side whose FIRST press quits (the
    reference oracle) is never subject to it and keeps its exact behaviour. Before #662 the exit
    was recorded and then ignored (`ref_exited` is None against a baseline, so `diff_steps` could
    not compare it), which is how 30 of 30 sessions waited 8 s and asserted nothing.
    """
    if not exited:
        raise CtrlCExitFailed(
            f"the confirm guard ({_CTRL_C_GUARD.pattern!r}) was on screen and the second Ctrl-C "
            f"was delivered, but the process was still running {exit_wait:g}s later — Jack must "
            f"exit when the confirmed press arrives")


def record_timing(timings, label, dt, cap, met, required, step=None):
    """Append ONE timing entry, always the same six fields.

    #662: a single constructor, because the defect this replaces was two call sites still writing
    the pre-Option-1 four-tuple. `_timing_line` unpacked five, so a four-field append was not a
    cosmetic drift — it raised ValueError in the middle of a capture and the job died as a crash
    rather than a verdict (pipeline 11033 job 271432: `not enough values to unpack (expected 5,
    got 4)` from `_timing_line`, called from `_drive_once`). Adding fields by hand at each site is
    what let that happen, so the fields are named once, here.

    #662 (per-step attribution): `step` is the step that was executing — `(index, label)`, or
    None for a wait recorded outside the step loop. It is what makes a wait attributable to a
    STEP rather than only to a label, so the fixed per-session cost (25 of 29 captures measured
    31.3-31.9 s) can be placed instead of inferred. It is carried in the entry — not in a second
    side-channel list — so a call site cannot record a duration and forget where it was spent.
    """
    timings.append((label, float(dt), float(cap), bool(met), bool(required), step))


# --- #662: the u7 debug sink, so the 30 s is PLACED and not hypothesised ----------------
_DEBUG_LINE = re.compile(r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z) "
                         r"\[DEBUG\] \[#\d+\] ")
_WORKER_POOL = "jack-worker-pool:"


def _debug_dt(line):
    """The sink line's OWN timestamp, or None when the line carries no parseable one."""
    m = _DEBUG_LINE.match(line)
    if not m:
        return None
    try:
        return datetime.datetime.strptime(m.group(1), "%Y-%m-%dT%H:%M:%S.%fZ")
    except ValueError:
        return None


def debug_arc(text, needle=_WORKER_POOL, context=2):
    """The sink lines AROUND each `needle` hit, with every gap between them annotated.

    #662, instrumentation only. The u7 capture spends a fixed ~30 s before its reply lands
    while all 27 other captures spend 0.10-0.32 s, and four measurements landing within
    0.14 s of 30.2 s say a BOUND was consumed to its end rather than work being slow. What
    the harness could not say is WHICH seam spends it. `run_graph_pool`
    (`crates/jack-core/src/agent.rs`) sits on the seam `turn_reply` measures and already
    writes `jack-worker-pool: claimed=... done=... ...` through `jack_provider::debug`, so
    the only thing missing was that sink, captured for that one session.

    `context` neighbour lines are kept on each side because a pool line says what the pool
    DID, not when it was reached: the line above and below it are what date it. Overlapping
    windows are merged and every jump between two printed lines carries its own delta, so a
    10 s hole in this window cannot be read as a 0.05 s one -- which is the error the earlier
    note on this issue made by quoting a total instead of an attribution.

    TEXT IN, TEXT OUT: no assertion, no bound, no retry. A sink that is missing, empty or
    unparseable yields an explanation instead of raising, because instrumentation must never
    change this job's verdict.
    """
    lines = text.splitlines()
    hits = [i for i, ln in enumerate(lines) if needle in ln]
    if not hits:
        return [f"[tui_parity_gate] debug-arc: {len(lines)} sink line(s), NO {needle!r} "
                f"line -- no work was claimed in this session"]
    keep = sorted({j for i in hits
                   for j in range(max(0, i - context), min(len(lines), i + context + 1))})
    out = [f"[tui_parity_gate] debug-arc: {len(lines)} sink line(s), {len(hits)} "
           f"{needle!r} hit(s), showing {len(keep)} line(s) around them"]
    prev_idx, prev_dt = None, None
    for i in keep:
        if prev_idx is not None and i != prev_idx + 1:
            out.append(f"[tui_parity_gate] debug-arc: ... {i - prev_idx - 1} sink line(s) "
                       f"not shown ...")
        dt = _debug_dt(lines[i])
        if prev_dt is not None and dt is not None:
            out.append("[tui_parity_gate] debug-arc: GAP +%.3fs"
                       % (dt - prev_dt).total_seconds())
        out.append("[tui_parity_gate] sink " + lines[i])
        prev_idx, prev_dt = i, (dt if dt is not None else prev_dt)
    if len(hits) > 1:
        first, last = _debug_dt(lines[hits[0]]), _debug_dt(lines[hits[-1]])
        if first is not None and last is not None:
            out.append("[tui_parity_gate] debug-arc: first->last pool line spans %.3fs"
                       % (last - first).total_seconds())
    return out


def print_debug_arc(path):
    """Print the worker-pool arc from the sink at `path`; never raise (#662).

    A sink that was never written is the most likely outcome of an instrumented run that
    died in startup, and it is a FINDING, not a crash: the process never reached its first
    log line. Named plainly for that reason, and the harness carries on, because a debug
    sink is a diagnostic and must never become the thing this job grades.
    """
    try:
        with io.open(path, encoding="utf-8", errors="replace") as f:
            text = f.read()
    except OSError as e:
        print(f"[tui_parity_gate] debug-arc: could not read the sink {path!r}: {e}")
        return
    for ln in debug_arc(text):
        print(ln)


def _check_timing_entries(timings):
    """The ONE arity check for timing entries, run before ANY line renders them.

    #662: the failure this refuses is job 271432's — an entry written by hand at a call site
    drifted to four fields while the renderer unpacked five, so the job died mid-capture as
    `ValueError` instead of reporting a verdict. A shape drift must fail here, in a message that
    names the constructor that cannot drift.
    """
    for entry in timings:
        if len(entry) != 6:
            raise ValueError(
                f"timing entry {entry!r} has {len(entry)} fields, expected 6 "
                f"(label, seconds, cap, met, required, step) — use record_timing(), not a raw "
                f"append")


def step_timing_summary(timings, step_wall, n_steps):
    """#662: one line per STEP, attributing the waits that step actually took.

    `timing_summary` pools every wait by LABEL for the whole session, so it can say a session
    spent 12.8 s waiting for the composer but not WHICH step spent it. That is why the uniform
    31.3-31.9 s of 25 of 29 captures had no owner inside a capture, and why the ~12 runner-min
    ceiling derivable from `DEFAULT_READY = 25.0` had never been measured. These lines are the
    owner: each step prints its own WALL time (measured by the driver's loop), then the waits
    recorded INSIDE it.

    A label is aggregated per STEP and never across steps: pooling `settle` over five steps is
    exactly the reading this line exists to make impossible. A wait recorded outside the step
    loop is still printed, by name, so it cannot vanish from the trace.

    A module-level function, not a closure, for the same reason as `timing_summary`: `--self-test`
    feeds it entries from several steps and proves the attribution does not pool.
    """
    _check_timing_entries(timings)
    groups, order = {}, []
    for label, dt, cap, met, required, step in timings:
        if step not in groups:
            groups[step] = {}
            order.append(step)
        agg = groups[step]
        if label not in agg:
            agg[label] = [0.0, 0, cap, 0]
        a = agg[label]
        a[0] += dt
        a[1] += 1
        if not met:
            a[3] += 1

    def _piece(label, agg):
        took, n, cap, missed = agg
        piece = f"{label}={took:.2f}s"
        if n > 1:
            piece += f"x{n}"
        piece += f"/{cap:.1f}"
        if missed:
            piece += "!TOLERATED"
        return piece

    lines, seen = [], set()
    for key, wall in step_wall:
        seen.add(key)
        idx, label = key
        parts = [_piece(lbl, a) for lbl, a in groups.get(key, {}).items()]
        lines.append(f"[tui_parity_gate] step {idx}/{n_steps} {label!r}: {wall:.2f}s "
                     + " ".join(parts))
    for key in order:
        if key in seen:
            continue
        parts = [_piece(lbl, a) for lbl, a in groups[key].items()]
        name = "(pre-step)" if key is None else repr(key)
        lines.append(f"[tui_parity_gate] outside any step {name}: " + " ".join(parts))
    return lines


def timing_summary(timings, n_steps, total):
    """Render the per-session timing line from recorded entries.

    A module-level function, not a closure, so `--self-test` can feed it EVERY kind of entry the
    driver writes — a met required wait, a repeated settle window, a tolerated best-effort miss, a
    guard row and an exit row — and prove the line renders. A shape drift then fails a test on the
    way in, instead of crashing a job on the way out.

    Labels are summed because a session hits some of them repeatedly (`settle` runs after every
    step): `settle=2.51sx4/0.6` reads "four settle windows, 2.51 s total, each capped at 0.6 s".
    A miss is flagged `!TOLERATED`, and only a BEST-EFFORT entry can miss: a required wait that
    expires raises `UnmetRequiredWait` before this line is reached, so it can never print as a
    quiet number.
    """
    _check_timing_entries(timings)
    agg, order = {}, []
    for label, dt, cap, met, required, _step in timings:
        if label not in agg:
            agg[label] = [0.0, 0, cap, 0, required]
            order.append(label)
        a = agg[label]
        a[0] += dt
        a[1] += 1
        if not met:
            a[3] += 1
    parts = []
    for label in order:
        took, n, cap, missed, required = agg[label]
        piece = f"{label}={took:.2f}s"
        if n > 1:
            piece += f"x{n}"
        piece += f"/{cap:.1f}"
        if missed:
            piece += "!TOLERATED"
        parts.append(piece)
    return f"[tui_parity_gate] timing: total={total:.2f}s steps={n_steps} " + " ".join(parts)


def require_met(label, met, cap, required, want=None):
    """#662 Option 1: the ONE place a wait's expiry may stay silent.

    `required=True` names a wait the capture cannot proceed without; expiring it raises, quoting
    the label, the cap and (when the caller gives it) what it was waiting for. Everything else is
    best-effort and returns False so the caller can carry on and the timing line can show it.

    A module-level function, not a closure, so `--self-test` pins both arms without a pty: the
    policy is only worth having if an expired required wait is proven to fail and an expired
    best-effort wait is proven to pass.
    """
    if met or not required:
        return met
    raise UnmetRequiredWait(
        f"wait {label!r} expired after {cap:g}s" + (f" without {want}" if want else "")
        + "; the capture is not of a settled frame and must not be recorded or compared")


def wait_until(pred, pump_once, sec, clock=None):
    """Wait for `pred` up to `sec`, ALWAYS evaluating it once after the final pump.

    #662: the last evaluation must not be skipped by any exit path. A wait that pumps a byte into
    the screen model and then reports the state it sampled *before* that pump declares UNMET for a
    predicate that has in fact just become true — the same "sampled a frame no render produced"
    class as #421/#442, one layer down. Every terminating path (`pred` true, EOF, cap expired)
    therefore reaches ONE shared evaluation of the post-pump screen.

    Extracted from the closure so the property is testable without a pty (see `self_test`).
    """
    clock = clock or time.time
    end = clock() + sec
    while clock() < end:
        if pred():
            return True
        if not pump_once():        # EOF: the child is gone, nothing more will arrive
            break
    return pred()


def settled_outcome(grid: str, expected: str) -> bool:
    """True once the frame carries the turn's settled outcome label (#482).

    A bounded, STATE-based predicate — not a longer `quiet()` window. It is False in the silent
    gap between `TurnSettled` (live row gone, idle hints back) and `TurnFinished` (label painted),
    and True only after the label has actually landed. `expected` is the fixture's deterministic
    outcome sentence; the caller omits the wait entirely on a side that has no such label.
    """
    return expected in grid and not turn_in_flight(grid)


# The assistant's REPLY wording is MODEL OUTPUT, not UI. The gate's mock cannot intercept the
# local reference (measured: 0 mock hits and a live-model greeting, because the reference's own
# configured endpoint wins over ANTHROPIC_BASE_URL), so the words differ run to run and would make
# even reference-vs-reference nondeterministic. Keep the block's PRESENCE and position (`● ` prefix)
# and mask only the text after it: a side that renders no reply block still diverges.
_REPLY = re.compile(r"^(●\s).+$")
# A reply longer than the column budget WRAPS: the renderer indents continuation rows by two
# spaces. The wrap point is a property of the (masked) model text, not of the TUI, so a
# continuation row is unmatched noise that shifts every row below it (measured: a one-line vs a
# two-line greeting made reference-vs-reference fail). DROP continuations, but only while inside
# a reply block — which a blank row ends — and never a status-bar row, whose own layout is UI.
_STATUSISH = re.compile(r"⏵|esc to interrupt|\? for shortcuts|❯")
# `1 MCP server failed · /mcp` is the MCP supervisor's startup verdict for the CALLER's config,
# not TUI behaviour; it appears on whichever side won the startup race (measured: one side only).
_MCPFAIL = re.compile(r"\s*·?\s*\d+ MCP servers? failed · /mcp\s*")
# #870 moved the startup vitals line from a raw `eprintln!` to a transcript NOTICE, so it is now a
# row the reference (which runs no such pass) never draws — and the pane WRAPS a long one onto
# further prefix-less rows, so masking the head alone would leave its tail compared as content.
# The whole RUN is declared for the same reason `_MCPFAIL` above is: it reports the CALLER's
# environment, not TUI behaviour. Anchored on the `vitals:` head so an ordinary `[note]` (a child
# starting, a model retry) stays compared, and the run ends at the first structural row — a
# composer/transcript rule or the wordmark art — so it can never eat the frame below it.
_VITALS = re.compile(r"^\s*(?:\[note\]\s*|-!-\s*)?vitals: ")
# Everything ABOVE the first TUI row is the reference wrapper's launcher preamble. It WRAPS (a
# long `[beast-sage] …` line continues on the next row with no prefix), so dropping only the
# `[tag]` rows leaves orphan continuation text that shifts the whole grid (measured: ref line 0 was
# `ALL=0)`, the tail of a banner line). Slice from the first row of the actual UI instead.
_TUI_ANCHOR = re.compile(r"[❯│╭╰┌└]|\? for shortcuts|^\s*[✱✻✳✽·]\s+\S+…|^● ")
# The startup BANNER is a declared non-comparison region (see the module docstring): the reference
# opens with a framed welcome box, Jack with a shading-ramp wordmark (with its identity line and rule
# under it). Collapse each side's banner to one marker so rows below stay aligned. Restrict the
# reference side to row 0 so a LATER boxed component (e.g. a permission prompt framed with ╭) is not
# swallowed as a banner.
_BANNER_REF_START = re.compile(r"^\s*╭")
_BANNER_REF_END = re.compile(r"^\s*╰")
# #795 made `toxic` the DEFAULT theme, and its identity line is the classic client's server-notice
# shape (`-!- Jack 0.2.0`), not the dark theme's `jack · …`. Both spellings are masked: the
# reference never carries either, so which one Jack prints is a brand difference, not a regression.
_BANNER_JACK = re.compile(r"^[ \t]*(?:jack · |-!- )")
# The #319 launch WORDMARK is brand art, not UI: block-glyph rows above the header, drawn only while
# the transcript is EMPTY — i.e. on the `paint`/`type` steps, which ARE grid-compared (`banner_lines`
# in `crates/jack-tui/src/tui.rs`, drawn from `TuiUi::draw`). The reference draws its own framed
# banner in the same place, so comparing the marks compares two deliberately different brands.
#
# Match the WORDMARK'S OWN glyph run — never a general box-drawing class. The composer rule
# (`─` U+2500), Jack's gutter (`│` U+2502) and the composer chevron (`❯`) appear in almost every row
# and must stay comparable; a class spanning box-drawing would silently eat the two rule rows that
# `conformance/fixtures/tui/parity/paint.txt` records.
#
# #773 replaced the ASCII shadow wordmark (`██╗`, `╚████╔╝`, …) with brush-script art drawn from a
# four-step shading RAMP, and no letterform spends a run of two `█` any more — matching on `█` alone
# would now mask a scattering of rows and leave the rest to be compared as content. So a mark is
# matched by its RAMP, at the first non-blank row, and then through the rows that carry nothing but
# art ink. The line-drawing letters stay in the class because the old marker is still reachable and
# cheaper to mask than to special-case. `│` U+2502 (the gutter) is deliberately NOT in it — that is
# what ends the block on the identity gateway and keeps a reply quoting art from being eaten.
_ART_RAMP = "\u2588\u2593\u2592\u2591"
_ART_GLYPHS = _ART_RAMP + "\u2550\u2551\u2554\u2557\u255a\u255d"
# Per-cell texture the art draws INSIDE a row: the `::` scatter, the `▄▀` edge caps and the `▌` edge
# bar (U+258C; `▐` U+2590 is its mirror, kept for symmetry). The #773 brush-script art also scatters
# ASCII `°`, `o`, `∘` (U+2218) and `·` (U+00B7) between its half-blocks as ink (see `toxic.ans`:
# the star field and the trailing spark on two rows), so all four are in the class.
_ART_EXTRA = ":|\u2584\u2580\u258c\u2590\u00b0o\u2218\u00b7"
# #809 replaced the 28-row brush art with the operator's 4-row braille wordmark, whose ONLY ink is
# braille (U+2800-U+28FF) — no ramp, quadrant or `::` glyph appears in it, so without this range
# every one of its rows compared as content and `paint`/`type` reddened on the operator's own name.
# Braille sits in neither the box-drawing nor the rule class, so the two composer rules and the
# `❯` still fall out; and it is a RANGE, not a bare glyph, because a braille cell is any of 256
# dot patterns and matching one literal would mask one row of four.
_ART_BRAILLE = "\u2800-\u28ff"
# Braille is FILL as well as ink: a row is nearly all braille cells, so a class without it would
# only accept the one cell the START/ROW alternation names and reject the rest of the row.
_ART_FILL = f" {_ART_GLYPHS}{_ART_EXTRA}{_ART_BRAILLE}"
# The `-!-` info column the `irc` splash draws BESIDE the art (#773): on any frame wide enough for
# the side-by-side layout those ASCII rows ride to the right of an art row, so an art row may end
# with one. It never opens a row, so it cannot swallow content that merely mentions `-!-`.
_ART_INFO = r"(?:\s+-!-[^\n]*)?"
# A START row carries art ink. The default wordmark's every letterform carries a RAMP glyph, but
# the #773 mark OPENS on a spacer row that is only `°`/`o` scatter plus its `-!-` info column, so an
# EXTRA glyph starts a block too. A CONTINUATION row only has to be entirely art ink, because the
# mark's lowest rows are pure `▄▀` caps, `::` scatter or a closing shadow run. Both must be entirely
# ink, so the `────` rule (whose `─` is in neither class) and a reply row still fall out.
_ART_START = re.compile(
    rf"^[{_ART_FILL}]*[{_ART_RAMP}{_ART_EXTRA}{_ART_BRAILLE}][{_ART_FILL}]*{_ART_INFO}$"
)
_ART_ROW = re.compile(
    rf"^[{_ART_FILL}]*[{_ART_RAMP}{_ART_EXTRA}{_ART_GLYPHS}{_ART_BRAILLE}][{_ART_FILL}]*{_ART_INFO}$"
)
# The one-row COMPACT mark (` ░ JACK ░`), still reached below `ART_MIN_WIDTH`.
_ART_COMPACT = re.compile(r"^[ \t]*\u2591 JACK \u2591[ \t]*$")
# The composer's HINT/status row is product copy (keymap summary, model/effort chip): declared
# non-comparison, same class as the banner. Both sides render exactly one such row; collapsing it
# to a marker keeps a side that renders none a divergence.
#
# #513: Jack's status row says `starting…` instead of the key hints between its first paint and
# the instant its key reader is live. That is the SAME product-copy row (the hints it replaces are
# already masked here), so it collapses to the same marker. The pattern is row-anchored so a
# transcript reply that merely contains the word "starting" is still compared as content.
_HINTS = re.compile(r"\? for shortcuts|↑↓ scroll|esc to interrupt|\? for help|^starting…$")
# Jack right-aligns a permission-MODE chip (measured: `default`) on the composer row the reference
# leaves bare. Same class as the hint copy. The tail must be a known mode word so typed text with
# runs of spaces is never mistaken for a chip; an unlisted chip makes the gate RED rather than
# silently masking. Typed echo LEFT of it is still compared. #295 U4 spells the mode out
# (`default permissions` / `bypass permissions`), so the word may carry the trailing noun.
_CHIP = re.compile(
    r"^(❯ .*?)\s{2,}(?:default|plan|acceptEdits|bypass|auto|ask)(?:\s+permissions)?\s*$"
)
# The reference's right-aligned model chip (`● high · /effort`) appears on the row below the
# composer once the hint text is gone (measured: present on the `type` step, absent at `paint` —
# timing, not TUI). Right-aligned only: a REPLY row starts `● ` at column 0 and is content.
_STATUSCHIP = re.compile(r"^\s+●\s.*·")
# #795: the `irc` status BAR (`[00:00] [operator(+jack)] [(unnamed)·0666cb1d] …`). It is the same
# declared non-comparison class as the hint copy — product status, not transcript — and every field
# is VOLATILE: the clock ticks, the nick is live, and the session id is per-run. It is anchored to
# the row's start and to a run of at least TWO bracketed fields, which is what separates it from the
# transcript row: `[10:42] <zoe> text` opens with the same clock bracket, but then writes the nick
# OUTSIDE any bracket, so it never satisfies the run and stays content.
_STATUS_BAR_IRC = re.compile(r"^\s*(?:\[[^\]]*\]\s*){2,}")
# The OPERATOR's nick on a `irc` transcript row, masked for the same reason the status bar is: it is
# live HOST IDENTITY, resolved from `ui.nick`, else the OS username, else `operator` — and neither
# `ui.nick` nor `USER` was seeded when the baselines were recorded, so the committed grids carry the
# RECORDING host's login (`operator`) while a runner renders its own (`sniffski`). The render is
# identical; only the handle differs, so it is masked rather than compared. Masked only in the
# speaker position — `[hh:mm] <nick> text`, so a reply quoting `<foo>` stays content — and only for
# a nick that is NOT Jack's: `<jack>` is a product CONSTANT (`irc::JACK_NICK`), so leaving it
# literal keeps the two speakers distinguishable and a wrong-speaker bug still diverges.
_TRANSCRIPT_NICK = re.compile(r"^(\s*\[\d{1,2}:\d{2}\]\s)<(?!jack>)([^>]*)>")


def _collapse_banner(lines: list[str]) -> list[str]:
    out: list[str] = []
    in_box = emitted = False
    # A row-0 box is the banner ONLY if it closes: an unclosed `╭` row is ordinary content (a
    # composer/prompt box), and collapsing it would erase the grid instead of masking a banner.
    row0_box = bool(lines and _BANNER_REF_START.match(lines[0])
                    and any(_BANNER_REF_END.match(ln) for ln in lines[1:]))
    for i, line in enumerate(lines):
        if i == 0 and row0_box:
            in_box = True
            if not emitted:
                out.append("<BANNER>")
                emitted = True
            continue
        if in_box:
            if _BANNER_REF_END.match(line):
                in_box = False
            continue
        # #870: the `irc` theme draws a notice as `-!- text`, which `_BANNER_JACK` matches too — so
        # a vitals notice would be swallowed HERE as if it were the identity line. Let it through
        # instead: `normalise`'s own `_VITALS` arm starts (and ends) that run, and the identity rows
        # above it still collapse to the one `<BANNER>` marker.
        if _VITALS.match(line):
            out.append(line)
            continue
        if _BANNER_JACK.match(line):
            if not emitted:
                out.append("<BANNER>")
                emitted = True
            continue
        out.append(line)
    return out


def normalise(text: str) -> list[str]:
    out = []
    in_reply = False
    in_art = False
    in_vitals = False
    lines = text.split("\n")
    # Slice the preamble ONLY when a launcher row actually precedes a UI row. Slicing at the first
    # anchor unconditionally cuts a unit's own transcript: Jack's grid has no launcher and its first
    # `❯` is the composer BELOW the turn history (measured: that hid `you ▸ hello world` and
    # `jack ▸ PARITYOK`, making a rendered turn look like an empty screen).
    first_launcher = next((i for i, ln in enumerate(lines) if _LAUNCHER.match(ln)), None)
    if first_launcher is not None:
        for i in range(first_launcher + 1, len(lines)):
            if _TUI_ANCHOR.search(lines[i]):
                lines = lines[i:]
                break
    for line in _collapse_banner(lines):
        # #870: a startup vitals notice WRAPS, so its tail arrives as prefix-less rows. Skip the
        # whole run and let the STRUCTURAL row that ends it fall through to be compared normally
        # (a rule or the wordmark) — those are exactly what the run must not eat.
        if in_vitals:
            if _is_rule_row(line) or _ART_START.match(line):
                in_vitals = False
            else:
                continue
        if _VITALS.match(line):
            in_vitals = True
            continue
        if _JSERR.search(line) or _LAUNCHER.match(line):
            in_reply = False
            continue                       # process noise: drop, so row counts stay aligned
        line = line.replace("\u00a0", " ").rstrip()  # cursor parking: NBSP pad and trailing pad
        # #795: the composer's prompt GLYPH is product copy — the reference draws a bare `❯`, the
        # toxic default draws the classic nick banner `[zoe] > `. Both are one marker row, so
        # canonicalise to the reference's own `❯` before the chip strip (which matches on it) to
        # keep a default-theme frame comparable. The nick is live (`joe`, `zoe`, …), so it is
        # consumed whole; only the row that IS the composer is touched — the transcript row
        # `[hh:mm] <nick> …` closes its bracket with `<`, never `>`.
        line = _COMPOSER_TOXIC.sub(lambda m: m.group(1) + "\u276f", line)
        # The transcript speaker's nick is live product state (see `_TRANSCRIPT_NICK`), so it
        # is masked here rather than compared: same row shape, same column, per-run name.
        line = _TRANSCRIPT_NICK.sub(lambda m: m.group(1) + "<n>", line)
        chip = _CHIP.match(line)
        if chip:
            line = chip.group(1).rstrip()
        if _HINTS.search(line) or _STATUSCHIP.match(line) or _STATUS_BAR_IRC.match(line):
            in_reply = False
            out.append("<HINTS>")          # declared non-comparison: product hint copy
            continue
        if not line.strip():
            in_reply = False               # blank row closes the reply block
            continue                       # blank rows carry no content
        if _ART_COMPACT.match(line) or _ART_START.match(line):
            in_reply = False
            in_art = True
            if not out or out[-1] != "<ART>":
                out.append("<ART>")        # ONE marker for the whole mark (art or COMPACT form)
            continue
        # A ramp-only row continues an art block already open (the mark's lower rows carry no
        # glyph from the class that STARTED it), so it is the SAME region, not content.
        if in_art and _ART_ROW.match(line):
            continue
        if _SPINNER.match(line) or _SPINNER_JACK.match(line):
            in_reply = False
            out.append("<SPINNER>")
            continue
        # #295/U1: the collapsed reasoning pill, `  ▸ thought <span>`. Masked to a fixed marker for
        # the same reason the spinner above is: the span is derived from `thinking_started.elapsed()`
        # (`crates/jack-tui/src/tui.rs:2786`, an `Instant::now()` at commit) and NO environment pin
        # reaches it — `JACK_TUI_ELAPSED_MS` pins the live status row's origin, not this. Measured:
        # `normalise` keeps `▸ thought 0s` and `▸ thought 12s` distinct, so leaving the span in
        # makes the byte-identical re-record arm compare two wall-clock samples and flake. Inert on
        # every existing capture: no committed fixture carries a pill row, so this cannot move a
        # baseline. The U1 shape RULE reads the RAW sidecar, never this, so the pill itself is still
        # judged — this only declares its duration non-comparison, exactly like `<SPINNER>`.
        if _THOUGHT_PILL.match(line):
            in_reply = False
            out.append("<THOUGHT>")
            continue
        reply = _REPLY.match(line)
        if reply:
            in_reply = True
            out.append(f"{reply.group(1)}<REPLY>")
            continue
        if in_reply and line[:1].isspace() and not _STATUSISH.search(line):
            continue                       # wrapped continuation of the reply block
        in_reply = False
        line = _CARD_SPAN.sub(r"\1<SPAN>", line)
        line = _MCPFAIL.sub("", line)
        line = _VERSION.sub("<V>", line)
        line = _UUID.sub("<SID>", line)
        line = _HEXID.sub("<SID>", line)
        out.append(line.rstrip())
    return out


# The `key` step's keystroke. `ctrl-<letter>` (also written `c-<letter>`) is the matching control
# byte, `ctrl-o` -> 0x0f and `ctrl-t` -> 0x14. This is the ONE step that presses a key rather than
# typing a string, and it exists because two #295 rows are reachable ONLY by a keypress: the U6
# fold and the U7 task list (`ctrl-t`). Both recorded `capture: DEFERRED` precisely because this
# vocabulary had no such step, so no scripted capture could press the key that opens the view — a
# keystroke-shaped gap, not a renderer one.
#
# `ctrl-o` IS NOT THE U6 FOLD. This comment claimed it was until a capture measured otherwise: a
# recorded `key ctrl-o` step paints the full-screen transcript view — frame `┌transcript · ctrl+o
# to close`, every row under a `│` gutter — and that view is deliberately UNCAPPED, because it
# exists to show everything (`run_full`'s counter-promise, `crates/jack-tui/src/tui.rs:6230`). The
# fold lives in the INLINE expansion instead: `run_inline` (`:6210`) applies the hanging indent and
# the `… +N chars` cap, and the toggle that splices it is reached by a CLICK on a collapsible row
# (`:1726`) or by `Enter` on a focused block (`BlockKey::Toggle`, `:3069`). Neither is expressible
# here — the command set below has no `click`, and `_KEY_RE` accepts only a control LETTER, so
# `key enter` and `key tab` are refused at parse time. A U6 fold witness therefore needs a new
# step kind, not a new byte: writing one out of `key ctrl-o` would assert the one view that is
# guaranteed to stay unfolded.
#
# A name outside that form is REJECTED at parse time rather than guessed at: a silently wrong byte
# would record a capture whose manifest claims a keystroke the side never received, which is the
# same class of lie the `raw_steps` flag is written only where the files are.
_KEY_RE = re.compile(r"(?:ctrl|c)-([a-z])")

# #662: `esc` is the ONE non-control key this step takes, and it is taken NARROWLY — it exists for
# a single measured job and refuses to become a general escape hatch.
#
# WHY IT IS NEEDED. u7's script opens the task-list panel with `key ctrl-t` and its next step is
# `ctrl-c`. While that panel holds the frame Jack's Ctrl-C is delivered and its guard notice is
# EMITTED, but `draw` renders the panel over `f.area()` and returns before the transcript, so the
# `[note] Press Ctrl-C again to exit` row is never painted (`crates/jack-tui/src/tui.rs:4605` and
# `:4609`, task-list branch; the notice lands in the model at `:7288`). The recorded `ctrl-c` grid
# is therefore byte-identical to the `key ctrl-t` grid — measured, all three legs of jobs 272619 and
# 272881, sha256 `cf91bfe3ea371b5a…` for both files in every leg — and `ctrl_c_guard` spends its
# whole 8 s cap printing `!TOLERATED`. That wait was reported rather than graded because the harness
# had no way to put the confirm guard where it can be seen.
#
# HOW THIS BYTE FIXES IT WITHOUT TOUCHING THE PRODUCT. ESC is `Key::ESC` -> `ComposerKey::Interrupt`
# (`crates/jack-tui/src/keymap.rs:705`), and the key reader routes that, when the task list is open,
# to `on_task_list()` — the same toggle `ctrl-t` drives (`crates/jack-cli/src/interactive.rs:4724`).
# So one ESC closes the panel, the transcript is drawn again, and the NEXT press's guard row is
# paintable: `ctrl_c_guard` becomes a graded, REQUIRED wait on u7 instead of a tolerated one.
#
# WHY A SECOND `key ctrl-t` WAS REJECTED, though the product honours it too. Step files are named
# from the step label (`_step_stem`), so two `key ctrl-t` lines write ONE `key-ctrl-t.txt`, the
# second overwriting the first. The panel grid the U7 chain exists to witness would be destroyed by
# the very step that closes it, and `load_baseline`/`--diff` would silently compare the closed frame
# against a committed fixture recorded while the panel was open. A distinct key is the whole point.
#
# WHY `key enter`/`key tab` STAY REFUSED. The block comment above promises `_KEY_RE` is not widened
# to dodge the U6 fold, and this is not a widening of it: ESC is not on the way to any block, and a
# fold witness still needs its own step kind. What this adds is the escape the U7 sequence needs and
# nothing else — `key esc` is not a substitute for `fold`.
_ESC_BYTES = b"\x1b"


def _key_bytes(name: str) -> bytes:
    low = name.strip().lower()
    if low == "esc":
        return _ESC_BYTES
    m = _KEY_RE.fullmatch(low)
    if not m:
        sys.exit(f"tui_parity_gate: unknown key {name!r} — the `key` step takes `ctrl-<letter>` "
                 "or `esc`")
    return bytes([ord(m.group(1)) - ord("a") + 1])


# The U6 fold witness is a SEQUENCE of two ordinary keys, not one control byte: `tab` focuses the
# tool block and `enter` on an EMPTY composer toggles it, splicing the inline expansion that
# `tool_render::visual_rows` folds (`crates/jack-tui/src/tui.rs:6210`, reached from `BlockKey::
# Toggle`). Neither is a control letter, so this is a separate step kind and `_KEY_RE` is NOT
# widened: `key enter` and `key tab` stay refused at parse time, as the block comment above
# promises. TAB is 0x09 and Enter 0x0d — byte-for-byte what a user's terminal sends.
#
# THE TOGGLE EXPANDS, IT DOES NOT COLLAPSE. `toggle_run` splices the inline body only when the
# run's `expanded` is false, and every new run is built `expanded: false`, so a freshly recorded
# tool run is collapsed and this step opens it. The step is named for what it reaches (the fold),
# not for a direction — a `collapse` name would be a lie on every capture this step records.
_FOLD_BYTES = b"\t\r"


def _fold_bytes(arg: str) -> bytes:
    if arg.strip():
        sys.exit(f"tui_parity_gate: `fold` takes no argument, got {arg!r} — "
                 "it is tab-then-enter, fixed by the keymap")
    return _FOLD_BYTES


def parse_script(path: str) -> list[tuple[str, str]]:
    steps = []
    for raw in open(path):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        cmd, _, arg = line.partition(" ")
        cmd = cmd.lower()
        if cmd not in ("paint", "type", "submit", "key", "fold", "ctrl-c", "wait"):
            sys.exit(f"tui_parity_gate: unknown step {cmd!r} in {path}")
        if cmd == "key":
            _key_bytes(arg)          # validate here, so a bad name fails before anything is driven
        if cmd == "fold":
            _fold_bytes(arg)         # no argument: the sequence is fixed by the keymap
        steps.append((cmd, arg))
    if not steps:
        sys.exit(f"tui_parity_gate: empty script {path}")
    return steps


# --- deterministic mock gateway ---------------------------------------------------------------
# A local upper-bound gateway returning a FIXED Messages SSE turn, so the transcript a side renders
# after `submit` is identical on both sides. A real gateway streams model-dependent text, making
# even reference-vs-reference nondeterministic (and irrelevant to what this gate measures).
def _sse_body(reply: str) -> bytes:
    events = [
        ("message_start", {"type": "message_start", "message": {"id": "parity", "type": "message",
            "role": "assistant", "content": [], "model": "parity", "stop_reason": None,
            "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": reply}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join(f"event: {n}\ndata: {json.dumps(d)}\n\n" for n, d in events).encode()


def _sse_thinking_body(reply: str, thinking: str) -> bytes:
    """One Messages SSE turn that STREAMS REASONING first (#295/U1), then the answer.

    The renderer's reasoning block is fed only by `thinking_delta` frames (`wire.rs` maps
    `content_block_delta`/`thinking_delta` to `Event::ThinkingDelta`), so a turn built from
    `_sse_body` above is structurally unable to witness U1 at all: it carries one `text_delta`
    and no thinking frame, whatever the renderer does. This body serves the SAME answer text with
    the reasoning block streamed in front of it, so the only delta a capture can show is the block
    U1 is about.
    """
    events = [
        ("message_start", {"type": "message_start", "message": {"id": "parity-thinking",
            "type": "message", "role": "assistant", "content": [], "model": "parity",
            "stop_reason": None, "stop_sequence": None,
            "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "thinking", "thinking": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "thinking_delta", "thinking": thinking}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("content_block_start", {"type": "content_block_start", "index": 1,
            "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 1,
            "delta": {"type": "text_delta", "text": reply}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 1}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join(f"event: {n}\ndata: {json.dumps(d)}\n\n" for n, d in events).encode()


# --- the #295/U6 tool-result scenario ---------------------------------------------------------
# A text-only turn can never render a tool row, so a capture built on it cannot witness U6 (a long
# tool result folding and truncating under its call). `--mock-tool Read` makes the FIRST model call
# a `tool_use` and the next one the end-turn, so the post-`submit` frame contains a REAL tool call
# and result. Both are fixed against the clean fixture repo, like everything else the gate drives:
# the `Read` returns one line of JSON the gate writes there, ~1000 characters, which is the shape
# U6 fixes (a one-line JSON blob that used to wrap into a flush-left stripe under its call).
MOCK_TOOL_NAME = "Read"
MOCK_TOOL_FILE = "long-tool-result.json"
MOCK_TOOL_CONTENT = json.dumps(
    {"matches": [f"crates/jack-tui/src/tool_render.rs:{n}:0" for n in range(1, 25)]},
    separators=(",", ":"),
) + "\n"

# --- the #295/U7 task-list scenario -----------------------------------------------------------
# The task panel is fed by a `TodoWrite` call's ARGUMENTS, not by a reply, so no text-only or
# tool-result capture can render it: `Read` yields a payload the renderer folds, while `TodoWrite`
# yields a CHECKLIST the renderer keeps as state. `--mock-tool TodoWrite` therefore answers the
# first model call with a `TodoWrite` carrying exactly the three statuses the panel must
# distinguish (`✔ completed`, `◼ in_progress`, `◻` anything else), and the next call with the
# end-turn text. No fixture file is written for this scenario — the capture lives in the ARGUMENT,
# which is the only place the renderer ever sees it (`capture_tasks`, `crates/jack-tui/src/tui.rs`).
#
# The three `content` strings are the witness's anchors, so they are fixed here and read back from
# this constant by the CI assertion rather than copied into the YAML — a copy would drift.
MOCK_TASK_TOOL_NAME = "TodoWrite"
MOCK_TASK_ITEMS = [
    {"content": "TASK_ALPHA_DONE", "status": "completed", "activeForm": "Finishing alpha"},
    {"content": "TASK_BETA_NOW", "status": "in_progress", "activeForm": "Doing beta"},
    {"content": "TASK_GAMMA_NEXT", "status": "pending", "activeForm": "Starting gamma"},
]
MOCK_TASK_INPUT = json.dumps({"todos": MOCK_TASK_ITEMS})

# The accepted `--mock-tool` scenarios, in ONE tuple: the CLI check and the gateway both read it,
# so a name cannot be accepted by the parser and then fail to reach the SSE body — which would
# record a capture whose manifest claims a scenario it never ran.
MOCK_TOOL_NAMES = (MOCK_TOOL_NAME, MOCK_TASK_TOOL_NAME)


def _sse_tool_body(tool_id: str, name: str, tool_input: str, first_text: str = "") -> bytes:
    """One Messages SSE turn whose LAST block is a `tool_use` — the shape the TUI executes."""
    events = [
        ("message_start", {"type": "message_start", "message": {"id": "parity-tool",
            "type": "message", "role": "assistant", "content": [], "model": "parity",
            "stop_reason": None, "stop_sequence": None,
            "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        ("content_block_start", {"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": first_text}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 0}),
        ("content_block_start", {"type": "content_block_start", "index": 1,
            "content_block": {"type": "tool_use", "id": tool_id, "name": name, "input": {}}}),
        ("content_block_delta", {"type": "content_block_delta", "index": 1,
            "delta": {"type": "input_json_delta", "partial_json": tool_input}}),
        ("content_block_stop", {"type": "content_block_stop", "index": 1}),
        ("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
            "usage": {"input_tokens": 1, "output_tokens": 1}}),
        ("message_stop", {"type": "message_stop"}),
    ]
    return "".join(f"event: {n}\ndata: {json.dumps(d)}\n\n" for n, d in events).encode()


class _MockGateway:
    """Serve a fixed SSE turn on 127.0.0.1 for every request until closed.

    `tool_use` is `(name, input_json)` for the U6 scenario: the FIRST request is answered with a
    `tool_use` and every later one (the follow-up carrying the tool result) with the end-turn text.
    Without it every request gets the text-only turn, byte-identical to what this gateway has
    always served.

    `reply` is the end-turn text for the U8 scenario (#295): pass `MOCK_REPLY_LONG` to serve a reply
    wide enough that the renderer must fold it. Omitting it keeps `MOCK_REPLY`, so the 120x40 oracle
    and every existing capture are untouched byte for byte.

    `thinking` is the streamed REASONING for the U1 scenario (#295): pass `MOCK_THINKING` to serve a
    `thinking_delta` block in front of the answer. Omitting it keeps the text-only body, which
    carries no thinking frame at all — so every existing capture stays byte-identical.

    `fault` is the REFUSAL for the U3 scenario (#295): pass a `(code, body)` pair to answer every
    model call with that status and body instead of an SSE turn, so the turn ends in the provider
    arm. Omitting it keeps the `200` + SSE path, so every existing capture stays byte-identical —
    and this is the only axis here that does not serve a turn at all.
    """
    def __init__(self, tool_use=None, reply=None, thinking=None, fault=None, delay=0.0):
        import http.server
        import threading
        self._lock = threading.Lock()
        self._hits = 0
        self._fault = fault
        self._delay = delay
        text = MOCK_REPLY if reply is None else reply
        self._text = (_sse_body(text) if thinking is None
                      else _sse_thinking_body(text, thinking))
        self._tool = (_sse_tool_body("parity-tool-1", tool_use[0], tool_use[1])
                      if tool_use else None)

        owner = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):  # silence per-request logging
                pass

            def _drain(self):
                # Read the WHOLE request before answering: closing with unread bytes sends an RST
                # that aborts the client's body read (the in-tree harness learned this in #244,
                # and the tool-result follow-up body is the largest this gateway will see).
                try:
                    n = int(self.headers.get("Content-Length") or 0)
                except ValueError:
                    n = 0
                if n:
                    self.rfile.read(n)

            def _reply(self, count=False):
                self._drain()
                if count:
                    # Only a MODEL call advances the scenario: a health GET must not consume the
                    # tool turn and leave the capture with no tool row.
                    with owner._lock:
                        hit = owner._hits
                        owner._hits += 1
                if owner._fault is not None:
                    # The U3 scenario: refuse EVERY request, model call or health probe alike. A
                    # health GET answering a refusal is deliberate — the axis is "the gateway is
                    # down", not "the second call failed" — and it keeps the served bytes
                    # independent of how many probes the client makes before submitting.
                    code, fbody = owner._fault
                    self.send_response(code)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(fbody)))
                    self.send_header("Connection", "close")
                    self.end_headers()
                    self.wfile.write(fbody)
                    return
                body = owner._text
                if count:
                    if owner._tool is not None and hit == 0:
                        body = owner._tool
                # #662 step 2: the SLOW-REPLY control. With `--mock-delay S` a served MODEL turn
                # lands S seconds late. Only model calls (`count`) are delayed: a startup health
                # probe must answer at once or the delay would be measuring the `ready` wait
                # instead of the turn wait. The capture must then FAIL loudly (`turn_reply` is a
                # REQUIRED wait on the UUT), never quietly snapshot the pre-reply frame. Default
                # 0.0, so every existing scenario serves its bytes at the same moment as before.
                if owner._delay and count:
                    import time as _t
                    _t.sleep(owner._delay)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                self._reply(count=True)

            def do_GET(self):
                self._reply()

        self._srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self._srv.server_address[1]}"
        threading.Thread(target=self._srv.serve_forever, daemon=True).start()

    def close(self):
        try:
            self._srv.shutdown()
        except Exception:
            pass


# --- PTY driver -------------------------------------------------------------------------------
def child_env(parent: dict, overrides: dict) -> dict:
    """The environment a driven command runs with: the CALLER's, with the gate's overrides on top.

    A hard whitelist (clear + set five vars) is wrong: the reference wrapper needs PATH to find
    `bun`/its runtime and needs HOME/config to start, so a whitelist turns every run into
    `INVALID` (exit 2) instead of a scoreable PASS/FAIL. capture_tui.py inherits env for the same
    reason. The caller must still export CLAUDE_LOCAL_NO_AUTO_UPDATE=1 so the oracle runs rather
    than rebuilding itself on launch.
    """
    merged = dict(parent)
    merged.update(overrides)
    return merged


def _composer_visible(grid_text: str) -> bool:
    """The composer is on screen. It is in the CONSTRUCTION frame (`TuiUi::crossterm` draws once
    before `run_interactive` does any setup), so it is the earliest possible "rendered" signal.

    Both composer SPELLINGS count. The reference and the dark theme open the row with the bare `❯`
    chevron, but the `toxic` DEFAULT draw (and `irc`) replaces it with the classic client's nick
    prompt (`[zoe] > `), so a chevron-only test never matches the default theme: every `paint` wait
    then burned its whole 25s `ready` cap and expired `!TOLERATED`, and `--record` refused the
    baseline outright ("a unit that never rendered") even though the frame had painted in 0.15s."""
    return ("❯" in grid_text or "? for shortcuts" in grid_text
            or any(_COMPOSER_TOXIC.match(ln) for ln in grid_text.splitlines()))


def _banner_visible(grid_text: str) -> bool:
    """The startup BANNER is on screen — Jack's identity header (`jack · …`) or the reference's
    framed welcome box, both of which `normalise` collapses to `<BANNER>`.

    This is a LATER signal than the composer: the runner fills the header AFTER the construction
    frame, once tool registration and the MCP/dynmem setup finish (`interactive.rs:808-845`), and
    the reference fills its greeting the same way. Snapshotting on the composer alone therefore
    captures a headerless screen whenever that fill outlasts `settle` (job 155476)."""
    return "<BANNER>" in normalise(grid_text)


def _utf8_stream_decoder():
    """A pty read boundary lands ANYWHERE — including in the middle of a multi-byte character.

    The 160x40 grid is mostly 3-byte box-drawing runes (a rule row is 160 × `\\u2500`), so a read
    boundary splits one on roughly two of every three chunks. Decoding each read on its own turns
    the half-read rune into U+FFFD and DISCARDS its bytes; pyte then renders a torn rule, and the
    app never repaints it because its own cell diff never saw the damage. That tear is what made
    two recordings of the SAME binary differ at the u6 `submit` step (row 10, #442). An
    incremental decoder HOLDS a split sequence until the rest of it arrives, so what the screen
    sees is the BYTE STREAM's text, not the read boundaries'."""
    import codecs
    return codecs.getincrementaldecoder("utf-8")("replace")


def _drive_once(cmd, steps, env, settle, ready, exit_wait, turn_wait, cwd, cols, rows,
                fault=False, must_settle=False, require_guard=True, settle_backed=None):
    import pty, time, select, signal, fcntl, struct, termios
    import pyte

    parent_env = dict(os.environ)
    pid, fd = pty.fork()
    if pid == 0:  # child
        os.environ.clear()
        os.environ.update(child_env(parent_env, env))
        os.chdir(cwd)  # the gate's own tree must never be the fixture (see fixture_cwd)
        os.execvp(cmd[0], cmd)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    screen = pyte.Screen(cols, rows)
    stream = pyte.Stream(screen)
    decoder = _utf8_stream_decoder()
    raw = bytearray()

    # --- #662 instrumentation: ATTRIBUTION ONLY -------------------------------------------
    # `timings` records how long each wait/settle actually took and whether it was MET (`True`) or
    # hit its cap (`False`). Nothing below changes a predicate, a bound, or a snapshot: the same
    # bytes still reach the same grid, so the recorded capture is byte-identical with or without
    # this. `_timing_line` is the only consumer, and it only PRINTS.
    timings = []
    # #662 (per-step attribution): `current_step` is the `(index, label)` of the step whose waits
    # are being recorded, and `step_wall` is the WALL time each step took. The waits alone cannot
    # account for a session: a step also writes, pumps and snapshots, so the difference between a
    # step's wall time and its recorded waits is the time spent doing the step itself. Both are
    # instrumentation only — no predicate, bound or snapshot reads them.
    current_step = None
    step_wall = []
    t_start = time.time()

    def pump(sec):
        end = time.time() + sec
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.1)
            if r:
                try:
                    c = os.read(fd, 65536)
                except OSError:
                    return False
                if not c:
                    return False
                raw.extend(c)
                stream.feed(decoder.decode(c))
        return True

    def quiet(sec, cap=10.0):
        """Pump until no byte has arrived for `sec` — a FIXED sleep snapshots mid-redraw.
        The git-aware greeting and status bar are filled in asynchronously; under load the gap
        between the first paint and that fill exceeded a fixed 0.6 s window (measured)."""
        last = time.time()
        end = time.time() + cap
        while time.time() < end:
            r, _, _ = select.select([fd], [], [], 0.1)
            if r:
                try:
                    c = os.read(fd, 65536)
                except OSError:
                    return False
                if not c:
                    return False
                raw.extend(c)
                stream.feed(decoder.decode(c))
                last = time.time()
            elif time.time() - last >= sec:
                return True
        return True

    def grid():
        return "\n".join(screen.display)

    def wait_for(pred, sec):
        """Wait for `pred` up to `sec`, ALWAYS re-evaluating once after the last pump.

        #662: the final evaluation must not be skipped by any exit path. A wait that pumps a
        byte into the screen model and then reports the state it saw *before* that pump declares
        UNMET for a predicate that has in fact just become true — the same "sampled a frame no
        render produced" class of defect as #421/#442, one layer down. The logic lives in
        `wait_until` so the property is pinned by a self-test without needing a pty.
        """
        return wait_until(lambda: pred(grid()), lambda: pump(0.1), sec)

    # `tw`/`tq` are the ONLY timing hooks: they call the real `wait_for`/`quiet` with the SAME
    # predicate and the SAME bound and return its result unchanged, then record (how long, against
    # which cap, whether the predicate was MET or the cap was hit).
    #
    # #662 Option 1: every call site DECLARES what an expiry MEANS. `required=True` is for a wait
    # the capture cannot proceed without — its expiry RAISES, naming the wait, the cap and the
    # predicate, instead of spending the bound and snapshotting whatever happened to be on screen.
    # The default is best-effort: a wait that only improves the odds (a live reference turn may
    # never idle; a side may paint no banner) and prints as `!TOLERATED` when it does not match.
    #
    # The distinction is per CALL SITE, not per label, because the same label means different
    # things on the two sides: on Jack a turn that never leaves the live row is a wrong capture,
    # while a live reference turn may legitimately never idle.
    def tw(label, pred, sec, required=False, want=None):
        t0 = time.time()
        met = wait_for(pred, sec)
        record_timing(timings, label, time.time() - t0, sec, met, required,
                      step=current_step)
        return require_met(label, met, sec, required, want)

    def tq(label, sec, cap=10.0, required=False, want=None):
        t0 = time.time()
        met = quiet(sec, cap)
        record_timing(timings, label, time.time() - t0, cap, met, required,
                      step=current_step)
        return require_met(label, met, cap, required, want)

    def _timing_line():
        """One line per session; formatting and the shape check live in `timing_summary`."""
        return timing_summary(timings, len(steps), time.time() - t_start)

    def attrs():
        """The PALETTE beside the text: each row, the `(fg, bg)` of every cell that is not default.

        `screen.display` drops SGR — measured on this host, feeding `48;5;236`/`38;2;255;0;0` through
        pyte leaves `display` plain while `buffer` keeps `bg='303030'`/`fg='ff0000'`. So the hue half
        of #319 can only be witnessed from here, and the recorder has to keep it or no fixture in
        this repo can ever carry a colour claim.

        SPARSE on purpose: a 160x40 frame is 6400 cells and a healthy render paints a few hundred,
        so this stays small, a diff of two sidecars reads as "the cells that changed", and an
        unpainted cell costs nothing. Rows are pyte dicts keyed by column (indexing a row as a LIST
        raises `AttributeError`), and an unwritten cell answers a default `Cell` rather than raising,
        so the sweep is safe at any window size.
        """
        out = {}
        for y in range(rows):
            row = screen.buffer[y]
            cells = {}
            for x in range(cols):
                c = row[x]
                if c.fg != "default" or c.bg != "default":
                    cells[str(x)] = [c.fg, c.bg]
            if cells:
                out[str(y)] = cells
        return out

    snaps = []
    attr_snaps = []
    exited = False
    painted = False
    for step_idx, (cmd_name, arg) in enumerate(steps, 1):
        # #662: EVERY path out of a step records its wall time, including the `ctrl-c` arm's
        # `continue`, so the attribution cannot silently drop the most expensive step. The step is
        # named the same way `step_labels` names a snapshot, so a line and its capture agree.
        step_key = (step_idx, f"{cmd_name} {arg}".strip())
        current_step = step_key
        t_step = time.time()
        if cmd_name == "paint":
            painted = tw("ready", _composer_visible, ready)
            # The paint snapshot must show the startup BANNER, not just the composer. The composer
            # is drawn in the construction frame, but Jack's identity header (`jack · …` ->
            # `<BANNER>`) lands only after the runner's tool/MCP setup fills it, and a `quiet`
            # window sees the setup's SILENCE as "settled" and snapshots a headerless screen. That
            # is why job 155476 recorded one u6 capture WITH the header and its re-record WITHOUT
            # it, reading DIFFERENT where the images were identical. Wait for the banner itself on
            # the same `ready` bound — the right signal, not a longer sleep and not a retry.
            banner_met = tw("banner", _banner_visible, ready)
            tq("settle", settle_window("paint", settle, settle_backed,
                                       painted and banner_met))
        elif cmd_name == "type":
            os.write(fd, arg.encode())
            # Wait for the echoed text to appear before snapshotting — otherwise the grid is
            # caught mid-redraw and even reference-vs-reference differs. A side that does NOT echo
            # (the old defect) times out and is snapshotted without it — a divergence, as intended.
            echo_met = tw("echo", lambda g: arg in g, ECHO_WAIT)
            tq("settle", settle_window("type", settle, settle_backed, echo_met))
        elif cmd_name == "submit":
            os.write(fd, b"\r")
            # Wait for the deterministic mock reply to land, so the post-turn grid is settled
            # rather than caught mid-stream (the timing-dependent divergence).
            #
            # #295/U3: but a FAILED turn streams no reply at all — the fault axis refuses every
            # model call, and `MOCK_FAULT_BODY` is deliberately built so it never carries
            # `MOCK_REPLY`. So on the fault axis this predicate can never become true: waiting on
            # it would burn the whole `turn_wait` on every capture and then snapshot whatever the
            # idle timer happened to catch. The right signal is the FAILURE itself — the `[error]`
            # notice the turn emits when it ends in the provider arm — so the settle stays
            # STATE-based, which is the same correction #421 made for the working row.
            # #662 Option 1: on the UUT this wait is REQUIRED — "the turn did not render its
            # reply" must fail the job, not quietly snapshot a mid-stream frame. On the reference
            # oracle it stays best-effort: a live turn there may never produce the mock's text.
            reply_pred = (lambda g: _FAIL_NOTICE in g) if fault else (lambda g: MOCK_REPLY in g)
            reply_met = tw("turn_reply", reply_pred, turn_wait, required=must_settle,
                           want=("the turn's failure notice" if fault else "the mock reply"))
            # #421: the reply TEXT is not the end of the turn. Until the in-flight row is gone a
            # later Ctrl-C is consumed as an INTERRUPT (no `[note]`), so a quiet window alone is
            # not enough: the frame can be silent, match after normalisation (both states mask to
            # `<HINTS>`), and still be a RUNNING turn. Settle on the TURN STATE before snapshotting
            # and before the next keystroke; the bound is best-effort (a live reference turn may
            # never idle), so a timeout proceeds exactly as before.
            idle_met = tw("turn_idle", lambda g: not turn_in_flight(g), turn_wait,
                          required=must_settle,
                          want="the turn to leave the live row (it was still in flight)")
            # #662/A: this used to wait for `settled_outcome_label` — the `#482` outcome row that
            # `_STOP_GATE_PREVENTED` names. That sentence stopped being painted when a31ae1e4
            # (`fix(conformance): stop the verification gate from drawing a second turn into the
            # capture`) pinned `JACK_VERIFY_GATE=0` in this harness: since #445 an UNAVAILABLE
            # judge is not a pass, so the closed judge port made every tool-free turn block twice
            # and end as `StopGatePrevented`. Pinning the gate off is deliberate and is the right
            # behaviour for a renderer measurement, so a clean turn now ends CLEAN and paints no
            # outcome row. The wait therefore could never be met again and only cost its whole cap
            # per session (measured: `turn_outcome=20.0s!UNMET` in 25 of 29 captures of job
            # 271238). What a clean turn really shows is the reply present with the live row gone
            # — and both of those are now REQUIRED waits above, which is strictly stronger than
            # this wait was: it asserts the settled frame instead of racing a label's arrival.
            tq("settle", settle_window("submit", settle, settle_backed,
                                       reply_met and idle_met))
        elif cmd_name == "wait":
            pump(float(arg))
        elif cmd_name == "key":
            # Press ONE key, then settle exactly as `type` does: the view the key opens is painted
            # asynchronously, so a fixed sleep would snapshot mid-redraw (the same race the `type`
            # echo wait exists for). No echo to wait for — a view toggle echoes nothing into the
            # composer — so the settle is the quiet window, and the snapshot is the grid it left.
            os.write(fd, _key_bytes(arg))
            # #662 step 2: `key` keeps the FULL window. Nothing reads the new bytes before this
            # snapshot (a view toggle echoes nothing), so the window is the whole guarantee — its
            # job is time-to-first-paint, not a byte gap, and no key/fold first-paint distribution
            # has been measured. See `settle_window`.
            tq("settle", settle_window("key", settle, settle_backed))
        elif cmd_name == "fold":
            # The U6 fold witness: focus the tool block, then toggle it. Written as ONE write of
            # two bytes because the key reader dispatches them in order — `tab` (FocusNext) lands
            # before `enter` (Toggle) — and settling between them would snapshot a focus ring the
            # step exists to move past. Same settle reasoning as `key`: the toggle paints
            # asynchronously and echoes nothing into the composer, so the quiet window is the
            # only honest settle.
            os.write(fd, _fold_bytes(arg))
            # #662 step 2: `fold` keeps the FULL window for the same reason as `key`.
            tq("settle", settle_window("fold", settle, settle_backed))
        elif cmd_name == "ctrl-c":
            label = f"{cmd_name} {arg}".strip()
            os.write(fd, b"\x03")
            # #662: ONE Ctrl-C does not quit Jack — it arms a confirm guard and paints the
            # `[note]` row. That row is what this step exists to WITNESS (it is in every committed
            # capture), and the old code could only obtain it by letting `exit_wait` expire: it
            # waited 8 s for an exit the first press cannot produce, then snapshotted. That cost
            # 8.0 s in 30 of 30 sessions of job 270741 and asserted nothing, because a baseline
            # carries no exit state (`ref_exited` is None) so the mismatch was never compared.
            # The window now ends at whichever real outcome lands — the process exited (the
            # oracle's contract) or the guard painted (Jack's) — and the frame is snapshotted
            # from that settled state, not from a timeout.
            t0_guard = time.time()
            confirm = False
            end = time.time() + exit_wait
            while True:
                try:
                    w, _ = os.waitpid(pid, os.WNOHANG)
                except ChildProcessError:
                    exited = True
                    break
                if w:
                    exited = True
                    break
                # Re-evaluated at the TOP of every iteration, so the state is sampled again
                # after each pump: a guard painted inside the final window still counts.
                if _CTRL_C_GUARD.search(grid()):
                    confirm = True
                    break
                if time.time() >= end:
                    break
                pump(0.1)
            # #662 Option 1: on the UUT the guard is REQUIRED wherever it is the press's known
            # product answer — otherwise a press that never produced its row is spent in silence
            # and the step snapshots whatever happened to be on screen.
            #
            # TWO distinct causes were measured for a missing guard, and only the first is a
            # defect the harness can grade:
            #
            #   1. THE TURN WAS STILL IN FLIGHT. The press is consumed as an INTERRUPT, so no
            #      `[note]` row is painted. Graded by the two REQUIRED waits above (`turn_reply`,
            #      `turn_idle`): if the turn never settles, they fail first and name the real
            #      cause, so this arm no longer has to guess from a spent 8 s.
            #   2. THE PRESS WAS SWALLOWED BY AN OPEN VIEW. On u7 the turn HAD settled
            #      (`turn_idle` met) and the guard still never painted, with the Ctrl-C frame
            #      BYTE-IDENTICAL to the preceding `key ctrl-t` frame (job 271253, both legs:
            #      `ctrl_c_guard=8.0s/8.0!UNMET`, no exit, `cmp` identical). An open task-list
            #      panel appears to own the frame the way it suppresses `❯` (see
            #      `check_task_list`), so the keystroke never reaches the exit path.
            #
            # (2) is a PRODUCT question — should an open view swallow Ctrl-C, or confirm over it?
            # — so it is REPORTED by `require_guard=False` on scripts that toggle a view, not
            # graded by a wait invented here. That is not a tolerance: it is the statement that
            # this harness has no observed answer for a case it cannot yet judge.
            #
            # The reference is best-effort on both: its first press simply quits.
            guard_met = exited or confirm
            guard_required = must_settle and require_guard
            record_timing(timings, "ctrl_c_guard", time.time() - t0_guard, exit_wait,
                          guard_met, guard_required, step=current_step)
            require_met("ctrl_c_guard", guard_met, exit_wait, guard_required,
                        want="the exit, or the `Press Ctrl-C again to exit` guard row "
                             "(neither painted: the press produced no product answer)")
            # Snapshot behaviour is UNCHANGED from main: settle only when the unit did not exit
            # (a correct idle Ctrl-C paints its `[note]` row asynchronously), then take the frame.
            # #662 step 2: the FIRST PRESS'S outcome (`guard_met`) backs this settle: either the
            # child exited or the guard row is already in the grid, so the window only has to
            # cover the trailing repaint. When neither landed the full floor is used — nothing
            # has vouched for the frame. (On u7 `require_guard=False` leaves the press reported,
            # not graded, and the full window still applies because the guard genuinely is not
            # there.)
            if not exited:
                tq("settle", settle_window("ctrl-c", settle, settle_backed, guard_met))
            snaps.append((label, grid()))
            attr_snaps.append((label, attrs()))
            if confirm:
                # Jack's documented two-press contract, now CHECKED. Only enforced when the guard
                # was actually on screen, so a side whose first press quits (the reference oracle)
                # keeps its exact behaviour and bytes.
                #
                # #662: the confirming press is sent as a PAIR `CONFIRM_GAP` apart, and that is
                # what makes the check independent of luck. Jack's window is measured from the
                # PREVIOUS press (`interactive.rs:1321-1335`, `CTRL_C_EXIT_WINDOW` = 800 ms), and
                # the clock started when the FIRST press was delivered — before the guard could
                # paint. The settle + snapshot + attribute sweep above therefore already spent
                # ~0.71 s of that 800 ms, so a single confirming press lands OUTSIDE the window,
                # is classified a fresh first press, RE-ARMS `last_ctrl_c` and exits nothing.
                # That is the 8 s non-exit that failed job 271494's u8-words `capture-b` while its
                # sibling `capture` exited in 0.02 s (same inputs, ~80 ms of headroom, one late
                # byte crossing it). Sending a pair fixes the GAP rather than the timing:
                #   press A  — inside the window -> double-press, Jack exits; outside -> re-arms;
                #   press B  — `CONFIRM_GAP` after A, so ALWAYS a double-press, so Jack exits.
                # If A already exited, B is never written, so a dead pty is never touched.
                t0_exit = time.time()
                os.write(fd, b"\x03")

                def _await_exit(deadline):
                    """Pump until the child ends or `deadline`; True if it ended."""
                    while True:
                        try:
                            w, _ = os.waitpid(pid, os.WNOHANG)
                        except ChildProcessError:
                            return True
                        if w:
                            return True
                        if time.time() >= deadline:
                            return False
                        pump(0.1)

                exited = _await_exit(time.time() + CONFIRM_GAP)
                if not exited:
                    try:
                        os.write(fd, b"\x03")
                    except OSError:
                        # The child ended between the check and the write; `_await_exit` below
                        # reaps it and reports the exit truthfully.
                        pass
                    exited = _await_exit(t0_exit + exit_wait)
                # `required=False` is deliberate and NOT a tolerance: this row is graded by
                # `require_exit_after_confirm` below, which raises with the product contract in
                # its message. If it did not raise, `exited` is True and no flag can print.
                record_timing(timings, "exit", time.time() - t0_exit, exit_wait, exited, False,
                              step=current_step)
                require_exit_after_confirm(exited, exit_wait)
            step_wall.append((step_key, time.time() - t_step))
            current_step = None
            continue
        snaps.append((f"{cmd_name} {arg}".strip(), grid()))
        attr_snaps.append((f"{cmd_name} {arg}".strip(), attrs()))
        step_wall.append((step_key, time.time() - t_step))
        current_step = None

    if not exited:
        try:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        except Exception:
            pass
    try:
        os.close(fd)
    except Exception:
        pass
    # #662: the per-step lines go out BEFORE the session total, so a capture's cost is readable in
    # the order it was spent: which step, how long it took, then the waits inside it. Printed per
    # attempt, like the session line, so a retry's spend is visible too.
    for _line in step_timing_summary(timings, step_wall, len(steps)):
        print(_line)
    # Printed per attempt (a retried session prints one line per attempt, which is itself a datum:
    # it shows whether the 31.4 s was spent on a run that later fell through to a retry).
    print(_timing_line())
    return snaps, exited, bytes(raw), painted, attr_snaps


def drive(cmd, steps, env, settle, ready, exit_wait, attempts, turn_wait, cwd, cols, rows,
          fault=False, must_settle=False, require_guard=True, settle_backed=None):
    """Drive `cmd`; retry when the process dies BEFORE it ever paints (a startup crash, not a
    rendering divergence). The reference oracle crashes ~1 run in 4 at startup; a retry makes the
    oracle deterministic without masking a side that renders the WRONG thing."""
    last = None
    for attempt in range(attempts):
        snaps, exited, raw, painted, attr_snaps = _drive_once(
            cmd, steps, env, settle, ready, exit_wait, turn_wait, cwd, cols, rows,
            fault=fault, must_settle=must_settle, require_guard=require_guard,
            settle_backed=settle_backed)
        last = (snaps, exited, raw, painted, attr_snaps)
        if painted or attempt == attempts - 1:
            return last
    return last


# The reference's HOME state decides its STARTUP FRAME: measured here, the same binary renders
# its framed welcome panel on the first launch per `HOME` and a bare composer on later launches
# (the box is a first-run affordance, not a property of the product). A baseline recorded in one
# home state therefore diverged against the other — the recorded-baseline PASS control caught it.
# Seeding a fresh HOME per side makes every run a first run, so the frame is a constant.
_SEED_CLAUDE_JSON = {
    "hasCompletedOnboarding": True,   # without it the reference opens the theme picker instead
    "numStartups": 999,
    "theme": "dark",
    # Notice/upsell counters: each unset one makes the reference open with a "what's new" row
    # (measured: `↑ Opus now defaults to 1M context` came from `lastReleaseNotesSeen`). These are
    # the reference's own release-note state, never TUI behaviour, so they must be constant.
    "lastReleaseNotesSeen": "9999.9.9",
    "hasSeenTasksHint": True,
    "hasSeenAutoDefaultNotice": True,
    "fullscreenUpsellSeenCount": 3,
    "opus1mMergeNoticeSeenCount": 6,
    "showSpinnerTree": False,
}


def seeded_home(base: str, side: str, project_cwd: str) -> str:
    """A fresh HOME for one side of the comparison, seeded so first-run UI is deterministic.

    Two first-run prompts are pre-answered, both measured: the theme picker (a truly empty HOME
    never reaches the composer — all four steps captured the picker) and the folder-trust dialog
    (with onboarding answered but no per-project entry, every step captured `Do you trust this
    folder?`). Everything else is empty, so per-project history cannot accumulate between runs and
    flip the startup frame. The home lives OUTSIDE the driven repo: a directory inside it would
    show up as an untracked file in the product's git-aware greeting.
    """
    home = os.path.join(base, f"home-{side}")
    shutil.rmtree(home, ignore_errors=True)
    cfg = os.path.join(home, ".claude-local")
    os.makedirs(cfg, exist_ok=True)
    seed = dict(_SEED_CLAUDE_JSON)
    seed["projects"] = {os.path.realpath(project_cwd): {"hasTrustDialogAccepted": True}}
    with open(os.path.join(cfg, ".claude.json"), "w") as f:
        json.dump(seed, f)
    return home


def fixture_cwd() -> str:
    """A fresh, CLEAN git repo as the driven commands' working directory.

    Running in the gate's own tree makes the fixture self-referential: the session greeting and
    branch notice quote whatever the caller has modified — and the caller is editing the gate, so
    every edit moves the screen (measured: `with a modified conformance/tools/tui_parity_gate.py
    and untracked .tmp/, _r340/`). A clean repo with a fixed branch, file and commit date makes the
    greeting deterministic. TUI_PARITY_CWD overrides it for a caller-provided fixture.
    """
    override = os.environ.get("TUI_PARITY_CWD")
    if override:
        os.makedirs(override, exist_ok=True)
        return override
    path = os.path.join(tempfile.gettempdir(), "tui-parity-fixture")
    shutil.rmtree(path, ignore_errors=True)
    os.makedirs(path)
    env = dict(os.environ,
               GIT_AUTHOR_NAME="parity", GIT_AUTHOR_EMAIL="parity@example.invalid",
               GIT_COMMITTER_NAME="parity", GIT_COMMITTER_EMAIL="parity@example.invalid",
               GIT_AUTHOR_DATE="2020-01-01T00:00:00Z",
               GIT_COMMITTER_DATE="2020-01-01T00:00:00Z")
    quiet_kw = dict(check=False, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        subprocess.run(["git", "init", "-q", "-b", "main", path], **quiet_kw)
        with open(os.path.join(path, "README.md"), "w") as f:
            f.write("tui parity fixture\n")
        subprocess.run(["git", "-C", path, "add", "README.md"], **quiet_kw)
        subprocess.run(["git", "-C", path, "commit", "-q", "-m", "fixture"], **quiet_kw)
    except OSError:
        pass                              # no git: a plain empty dir is still deterministic
    return path


# --- recorded baseline ------------------------------------------------------------------------
def step_labels(steps):
    return [f"{c} {a}".strip() for c, a in steps]


def _step_stem(label):
    return re.sub(r"[^A-Za-z0-9]+", "-", label).strip("-")


def _step_file(dir_path, label):
    return os.path.join(dir_path, _step_stem(label) + ".txt")


# The RAW sidecar beside a normalised step. `normalise()` is lossy BY DESIGN — it masks banners and
# chips, collapses a reply block to `● <REPLY>`, and drops wrapped continuations — so a normalised
# file can never witness what was actually painted. This one keeps the pyte display verbatim, for
# assertions that are about layout. `--diff` never reads it: steps are named by the manifest.
_RAW_SUFFIX = ".raw.txt"


def _raw_step_file(dir_path, label):
    return os.path.join(dir_path, _step_stem(label) + _RAW_SUFFIX)


# The PALETTE sidecar beside a capture step: `{"<row>": {"<col>": ["<fg>", "<bg>"], ...}, ...}`,
# holding only cells whose colour is not the terminal default. The raw sidecar keeps the TEXT and
# therefore cannot witness a hue — pyte drops SGR from `screen.display` while keeping it in
# `screen.buffer`, so colour needs its own file. Written in the CAPTURE path only, like
# `_RAW_SUFFIX`; a capture recorded before this existed simply has no attribute file, and
# `--diff` ignores both kinds in either direction.
_ATTR_SUFFIX = ".attrs.json"


def _attr_step_file(dir_path, label):
    return os.path.join(dir_path, _step_stem(label) + _ATTR_SUFFIX)


# --- the U6 tool-block layout rule (#295; TWO measured shapes after #319) ----------------------
# TWO renderer shapes are in the tree's history; the self-test feeds neither an invented grid:
#   fold  (pre-#319, p6281 job 87252 @ d287cd8f): `● Read(…)`, `  ⎿  {…` lead-in, indented
#         continuation, `… +825 chars` marker when the result is cut.
#   layer (#319, p6636 job 99759 @ 79950fa5): `» read <path>  ✔ ok 0.0s · 2 lines` — the result is
#         COLLAPSED into the row's line-count tail. There is no `⎿` lead-in and no payload body row;
#         the block ends at the first blank row.
# The rule accepts either measured shape and still rejects the pre-fold flood (payload flush-left at
# column 0 under a bare `  ⎿`). COVERAGE LIMIT, stated rather than implied: the layer shape is
# measured only in its collapsed form (the long fixture summarised as `· N lines`); an expanded
# long-result variant of the layer has NOT been observed, so this arm does not assert one.
# It runs on the RAW sidecar: `normalise()` drops the lead-in and the continuation, so a
# normalised file cannot witness either layout.
# #319 replaced the borrowed `⎿` result lead with Jack's own `↳`. BOTH are accepted here, and that
# is deliberate rather than lax: the accept arm in `--self-test` below is a MEASURED artifact grid
# carrying `⎿`, so overwriting the glyph would leave that arm asserting a shape no rule reads any
# more — the printed-shape-with-a-green-job failure this file keeps having to guard against. Both
# leads are three characters wide, so the payload column (5) is identical either way.
_RAW_LEADS = ("  ⎿", "  ↳")


def _lead_of(row):
    """The result lead-in `row` starts with, or `None`. See [`_RAW_LEADS`] for why both pass."""
    for lead in _RAW_LEADS:
        if row.startswith(lead):
            return lead
    return None


_LAYER_CALL = re.compile(r"^\s*»\s+")
_LAYER_TAIL = re.compile(r"[✔✘]\s*\w+.*·\s*\d+\s+lines?\b")
_TRUNC_RE = re.compile(r"… \+\d+ chars?\s*$")

# The THIRD shape: the `toxic` DEFAULT theme's server-notice tool row, `-:- jack reads: <path>`
# with the verdict as a bracketed tag (`crates/jack-tui/src/irc.rs:118`, painted at
# `crates/jack-tui/src/tui.rs:4745`). It is not a variant of the two above: it has no `»` lead and
# no parenthesis envelope, so before this the rule found NO call row on a default-theme grid and
# red on a perfectly correct capture ("no tool-call row (● or » Read)"). That is the same
# printed-shape-with-a-green-job failure the block comment above is about, so the arm is a third
# measured shape rather than a loose glyph test.
#
# MEASURED, not invented: `capture-u6` of CI pipeline 47601481143, job `tui-parity` — the grid the
# rule red on — carries exactly
#     [00:00] -:- jack reads: /tmp/tui-parity-fixture/long-tool-result.json   [ok 0.0s]
# `toxic` became the default in #795 (`theme.rs:256`), which is why an unpinned chain records it.
# The verb is a separate, inflected word (`reads`/`runs`/`edits`) chosen by
# `crate::irc::tool_verb`, so the tool is matched by mapping name → verb exactly as the renderer
# does; a substring test would miss `Bash`→`runs`, `WebFetch`→`fetches` and `Task`→`dispatches`,
# while a prefix test alone would accept `Read` on a `reads` row from any other tool.
_TOXIC_CALL = re.compile(r"^(?:\[\d\d:\d\d\]\s+)?-:-\s+jack\s+\w+:")
_TOXIC_TAIL = re.compile(r"\[(?:ok|err|denied)\b[^\]]*\]\s*$")
_TOOL_VERBS = {
    "bash": "runs", "read": "reads", "write": "writes", "edit": "edits", "grep": "greps",
    "glob": "globs", "webfetch": "fetches", "websearch": "searches", "task": "dispatches",
}


def _is_toxic_call_of(row, tool):
    """True when `row` is a `-:-` call row for `tool` — the verb is the tool's own (§`_TOOL_VERBS`)."""
    verb = _TOOL_VERBS.get(tool.lower(), "runs")
    return bool(_TOXIC_CALL.match(row)) and f"{verb}:" in row.split("-:-", 1)[-1]


def _is_call_row(row, tool):
    if "●" in row and tool in row:
        return True
    if _LAYER_CALL.match(row) and tool.lower() in row.lower():
        return True
    return _is_toxic_call_of(row, tool)


def check_tool_block(raw_rows, tool="Read", require_truncation=True):
    """Judge the RAW grid layout of one tool-call block. Returns `(ok, reason)`.

    The block runs from the call row to the first blank row. For the fold shape the fold is
    asserted three ways, each of which the pre-fold renderer failed: the lead-in carries payload,
    every continuation row is indented, and a long result ends in a truncation marker. For the
    layer shape the result is collapsed into the call row, so the arm asserts that tail and that
    no long payload is painted flush-left beneath the call. The toxic default's `-:-` row is the
    same COLLAPSED posture in its own spelling, so it is judged by the same two assertions with
    the verdict in a bracket tag; see [`_TOXIC_CALL`].
    """
    calls = [i for i, r in enumerate(raw_rows) if _is_call_row(r, tool)]
    if not calls:
        return False, (f"no tool-call row (●, » or -:- {tool}) in the RAW grid")
    call = calls[0]
    toxic = bool(_TOXIC_CALL.match(raw_rows[call]))
    if toxic and not _TOXIC_TAIL.search(raw_rows[call]):
        return False, "the -:- call row carries no verdict tag ([ok …]): " \
            + repr(raw_rows[call][:64])
    if not toxic and _LAYER_CALL.match(raw_rows[call]) and "●" not in raw_rows[call]:
        if not _LAYER_TAIL.search(raw_rows[call]):
            return False, "the » call row carries no result tail (✔/✘ … · N lines): " \
                + repr(raw_rows[call][:64])
        block = []
        for r in raw_rows[call + 1:]:
            if not r.strip():
                break
            block.append(r)
        for r in block:
            if r.lstrip().startswith(("{", '"')):
                return False, "a layer call paints its result flush-left beneath the call: " \
                    + repr(r[:24])
        return True, ""
    if toxic:
        # The verdict is on the row, so the result is collapsed exactly as the layer shape's is:
        # assert no payload was painted under it. Unlike the layer arm the block is bounded by the
        # first blank AND by the next `-:-`/speaker row, because the measured `-:-` grid puts the
        # reply layer directly under the call with no blank between (rows 30-31 of the
        # 47601481143 artifact), so a bare blank-row bound would swallow the reply.
        for r in raw_rows[call + 1:]:
            if not r.strip() or _TOXIC_CALL.match(r) or r.startswith("["):
                break
            if r.lstrip().startswith(("{", '"')):
                return False, "a -:- call paints its result flush-left beneath the call: " \
                    + repr(r[:24])
        return True, ""
    leads = [i for i, r in enumerate(raw_rows) if i > call and _lead_of(r)]
    if not leads:
        return False, "no result lead-in (⎿ or ↳) row beneath the tool call"
    i = leads[0]
    row = raw_rows[i]
    lead = _lead_of(row)
    if lead is None:
        return False, "the result lead-in does not start at the two-space indent: " + repr(row[:16])
    if not row[len(lead):].strip():
        return False, "the result lead-in row carries no payload (the result must start on it)"
    block = []
    for r in raw_rows[i:]:
        if not r.strip():
            break
        block.append(r)
    for r in block[1:]:
        if not r.startswith("  "):
            return False, "a continuation row is not indented: " + repr(r[:24])
    if require_truncation and not any(_TRUNC_RE.search(r) for r in block):
        return False, "no truncation marker (… +N chars): a long result was not truncated"
    return True, ""


# --- the U6 FOLD rule: the EXPANDED block, which `check_tool_block` cannot judge --------------
# `check_tool_block` above cannot witness this slice, and the reason is structural rather than a
# gap in its assertions: on the #319 `»` shape it takes the LAYER branch, asserts the `· N lines`
# tail and that no payload sits flush-left, then RETURNS without ever looking at a body row —
# because the collapsed shape HAS no body. Wiring a fold capture to that rule would produce a
# green that asserts nothing about the fold, which is precisely the "printed shape with a green
# job" failure. So this is a second rule, not a stricter flag on the first.
#
# What it judges, from the renderer's own constants (`crates/jack-tui/src/tool_render.rs`):
#   * the call row, now led by `▶` because `mark_focus_row` (`crates/jack-tui/src/tui.rs:6067`)
#     swaps the row's first lead glyph for `FOCUS_GLYPH` when the block holds focus. AFTER A
#     `fold` STEP THE `»` LEAD IS GONE, so a rule keyed on `»` alone would red on a correct
#     capture. Both leads are accepted here.
#   * a body lead-in row starting `  ⎿  ` (`TOOL_RESULT`, :30 — payload begins at column 5). The
#     collapsed shape has NO such row, so its absence is the mutant detector for a `fold` step
#     that sent nothing: a capture that never expanded fails here rather than passing quietly.
#   * every further body row hanging at the five-space `TOOL_RESULT_CONT` (:32) indent. This is the
#     U6 defect stated directly: a payload column of 0 is the pre-fold flood. The body is bounded
#     by THAT INDENT and not by the first blank row, because the measured grid puts the reply layer
#     directly under the call with no blank between (see the comment at the loop).
#   * a `… +N chars` tail on the last body row (`ROW_SHOW`, :49 — a single logical row longer than
#     192 columns is cut).
# No row COUNT is asserted: the body is `card_body`'s lines and each folds to
# ceil(min(len, ROW_SHOW)/ROW_WRAP) rows, so the count moves with the fixture while the shape does
# not. Row counts are the brittle thing to pin here, not the indentation.
_FOLD_CALL = re.compile(r"^\s*[»▶]\s+|^(?:\[\d\d:\d\d\]\s+)?-:-\s")
_FOLD_CONT = "     "          # TOOL_RESULT_CONT: five spaces, payload at column 5


def check_folded_block(raw_rows, tool="Read"):
    """Judge the RAW grid of an EXPANDED tool block. Returns `(ok, reason)`.

    Distinguishes the fold from the flood: the payload must hang at column 5 under its call, and a
    long logical row must carry a truncation marker. See the block comment above for why this
    cannot be folded into `check_tool_block`.
    """
    calls = [i for i, r in enumerate(raw_rows)
             if _FOLD_CALL.match(r) and (tool.lower() in r.lower()
                                         or _is_toxic_call_of(r, tool))]
    if not calls:
        return False, f"no call row (», ▶ or -:- {tool}) in the RAW grid"
    call = calls[0]
    # The verdict is a `✔/✘ … · N lines` tail on the `»` shapes and a `[ok …]`/`[err …]` tag on the
    # toxic default's `-:-` row (`tui.rs:4745`). Both are asserted: on the toxic row the tag is the
    # ONLY result cell, so a capture that lost it has lost the outcome and must not pass on the
    # body alone.
    if _TOXIC_CALL.match(raw_rows[call]):
        if not _TOXIC_TAIL.search(raw_rows[call]):
            return False, "the -:- call row carries no verdict tag ([ok …]): " \
                + repr(raw_rows[call][:64])
    elif not _LAYER_TAIL.search(raw_rows[call]):
        return False, "the call row carries no result tail (✔/✘ … · N lines): " \
            + repr(raw_rows[call][:64])
    leads = [i for i, r in enumerate(raw_rows) if i > call and _lead_of(r)]
    if not leads:
        return False, ("no result lead-in row starting " + repr(_RAW_LEADS)
                       + ": the block is still COLLAPSED, so the `fold` step never expanded it")
    i = leads[0]
    lead = _lead_of(raw_rows[i])
    if not raw_rows[i][len(lead):].strip():
        return False, "the result lead-in row carries no payload (the result must start on it)"
    # The body runs lead-in plus every row that hangs at column 5. NOT "until the first blank row":
    # the measured grid puts the reply layer directly under the call with no blank between
    # (`… ✔ ok 0.0s · 2 lines`, then `[jack] …`, then `│ PARITYOK` — rows 29-31 of the committed
    # `capture-160x40-u6/002-main-g3caea861/submit.raw.txt`), so a blank-row bound would swallow
    # the reply and red on a CORRECT expanded capture. The indent itself is the boundary, which is
    # also what makes a flush-left payload end the body early and then fail the marker check below.
    block = [raw_rows[i]]
    j = i + 1
    while j < len(raw_rows) and raw_rows[j].startswith(_FOLD_CONT):
        block.append(raw_rows[j])
        j += 1
    if not any(_TRUNC_RE.search(r) for r in block):
        return False, ("no truncation marker (… +N chars) on any row hanging at column 5: a long "
                       "result was not folded/truncated — a payload that ended the body early is "
                       "the flush-left flood")
    return True, ""


# #295/U1: the collapsed reasoning PILL. Mirrors the renderer's own format string,
# `format!("  {THINK_GLYPH} thought {span}")` (crates/jack-tui/src/tui.rs:6259) with
# `THINK_GLYPH = '\u{25b8}'` (`▸`) at tui.rs:641. Two leading spaces, the glyph, the word, a span.
# The span is matched as `\S+` and never asserted: it comes from `thinking_started.elapsed()`
# (tui.rs:2785-2790, an `Instant::now()` at commit), which no environment pin reaches, so pinning
# it here would assert a race. The load-bearing half of this rule is the NEGATIVE arm below.
_THOUGHT_PILL = re.compile(r"^\s{2}\u25b8 thought \S+\s*$")
# The EXPANDED reasoning prefix, `THINKING_PREFIX` (tui.rs:87): `  ⋯ `. A grid carrying it is a
# reasoning block drawn per line, which is the pre-#358 shape and the exact opposite of U1.
_THOUGHT_EXPANDED = "  \u22ef "

# The finished tool card's wall-clock SPAN: `» read <path>  ✔ ok 0.0s · 2 lines`
# (`tool_render::card_header`) and the run summary's `▸ 3 calls  ✔ ok 0.0s` / `✘ 0.1s`
# (`tool_render::run_summary`). Both format it through `status::fmt_span` off a per-call `Instant`,
# and NO environment pin reaches it — `PINNED_RENDER_ENV`'s `JACK_TUI_ELAPSED_MS` pins the live
# STATUS ROW's origin, not a finished call's duration. Masked to a fixed marker for exactly the
# reason `<THOUGHT>` and `<SPINNER>` are: it is not layout.
#
# This mask became load-bearing at #319. While the card's head was `● `, `_REPLY` rewrote the whole
# row to `● <REPLY>` and hid the span BY ACCIDENT. Measured in this file: with the old head,
# `✔ ok 0.0s · 2 lines` and `✔ ok 0.1s · 2 lines` normalise identically; with the new `» ` head they
# do not, so the byte-identical re-record arm — two captures of the SAME binary — began failing on a
# tenth of a second (CI pipeline 10409, job 248814). Only the SPAN is masked: the verdict glyph, the
# `exit N`, the result phrase and the `· N lines` volume all still compare, so a card that lost its
# tail or changed its line count still diverges. The U6 shape witnesses read the RAW sidecar, which
# still carries the span verbatim, so nothing they judge is hidden by this.
_CARD_SPAN = re.compile(r"([\u2714\u2718] (?:ok )?)(\d+m\d+s|\d+(?:\.\d+)?s)\b")

# #295/U4: the bottom chrome's two worded claims. `PermMode::Default.label()`
# (crates/jack-tui/src/keymap.rs:602) is the CHIP text, drawn right-aligned on the composer row;
# the bare wire token `default` is what U4 replaced. The footer's mode-cycle hint is drawn as
# `shift+⇥ mode` — the KEYMAP name for that action is "shift+tab" (the renderer's own witness at
# tui.rs:10284 prints it that way), so anchoring on the drawn form here is deliberate: a grid
# carries glyphs, not key names.
_MODE_CHIP_LABEL = "default permissions"
_MODE_CHIP_BARE = "default"
_FOOTER_MODE_KEY = "shift+\u21e5 mode"
# #295/U3: the FAILED TURN's one-line cause. `StopReason::footer()`'s Error arm is the generic
# `failed` (`crates/jack-tui/src/lib.rs:136`); the cause that must REPLACE it is
# `provider_failure_detail`'s sentence (`crates/jack-core/src/agent.rs:6643`, `provider: {err}`),
# drawn with no prefix on the status row and with an `[error] ` prefix in the transcript.
#
# The STATUS ROW is the LAST row of the frame — the layout's final `Constraint::Length(1)` chunk
# (`crates/jack-tui/src/tui.rs:4494`) — measured: row 39 of
# `capture-160x40-u6/002-main-g3caea861/submit.raw.txt` carries the §10.2 gate sentence.
#
# The transcript NOTICE (`[error] ` from `UiEvent::Error`, `tui.rs:6975`) and its WRAP CONTINUATION
# rows are the rest of the region: at 160 columns the sentence is ~183 characters, so the transcript
# (a wrapping `Paragraph`) is the only place a full one is painted, while the one-row status row
# clips at the pane edge. Both belong to the cause, so both are judged — and neither may be confused
# with the VERDICT, which is what the status row must not be reduced to.
_FAIL_NOTICE = "[error]"
# A prefix of the sentinel this long is a cause CLIPPED past the pane rather than a coincidence.
# Read against `MOCK_FAULT_SENTINEL`, so the probe is the served phrase's own opening words
# (`rejected by …`), not generic prose any row could carry.
_FAULT_MIN_PREFIX = 12
# #295/U5: the defect is a title fused into a RULE, which drew as `jack──────…` — the transcript's
# top border carrying the session header. A rule row is a run of U+2500; the identity header is the
# `jack · …` line. They must never meet: not on the same row, and not on adjacent rows, because the
# fused shape ate the blank gap that separates the header from the transcript.
_RULE_CHAR = "\u2500"
_RULE_MIN = 8                      # a rule, not a stray glyph in prose
_HEADER_PREFIX = "jack \u00b7 "
# #295/U8: the ANSWER GUTTER. An answer row opens with `│ ` (U+2502 then a space); a continuation
# that restarts at column 0 is the defect the indent removes. The speaker row that opens an answer
# block is `[jack]` — the engine, not the operator's `you ▸` prompt row — so the block is located
# by that prefix and read forward as the FIRST CONTIGUOUS gutter run. Every committed 160x40
# capture draws the answer block TWICE (two `[jack]` rows, two identical blocks), so a whole-file
# count would red on a correct render; the first run is the one the message produced.
_ANSWER_GUTTER = "\u2502 "
_SPEAKER_JACK = "[jack]"
# #295/U7: the task-list PANEL. The renderer draws it as
# `Block::default().borders(Borders::ALL).title(format!("task list · {n}{close}", …))`
# (crates/jack-tui/src/tui.rs:4383-4402), so the top border is a SQUARE corner `┌` with the title
# flush against it, and the body rows are `│` + `{mark} {content}` with the marks the renderer's own
# mapping produces: `completed` → `✔` (U+2714), `in_progress` → `◼` (U+25FC), anything else →
# `◻` (U+25FB). Those three glyphs are the renderer's, not invented here.
_TASK_TITLE = re.compile(r"^\u250c\s*task list \u00b7\s*(\d+)\b")
_TASK_TITLE_TEXT = "task list \u00b7 "
_TASK_MARKS = {"completed": "\u2714", "in_progress": "\u25fc"}
_TASK_MARK_OTHER = "\u25fb"
# The OVERLAY corner set. The panel is a full-frame view that returns before any chat row is
# painted (tui.rs:4409), so a rounded box is some other widget, not the task list.
_TASK_ROUND_CORNERS = ("\u256d", "\u256e", "\u2570", "\u256f")

# #319: the two SPEAKERS. The renderer identifies a speaker by a SHAPE first and a hue second
# (docs/spec/tui/speaker-identity.md §1), so the SHAPES are judgeable in a monochrome pty grid
# even though the palette is not — which is the whole reason this rule can exist as a guard at
# all. The shapes are the renderer's own constants, read from the tree rather than invented:
#   user — `USER_PROMPT` = `operator@jack ❯ ` (crates/jack-tui/src/tui.rs:57), so the typist's
#          turn is a COMMAND with a wordmark, not a bare echo of what they typed;
#   jack — `JACK_LABEL` = `[jack]` (:65) followed by the pinned clock, over a full-height
#          `JACK_GUTTER` = `│ ` (:78) that prefixes every row of the reply.
# The clock after the label is pinned by the capture (`JACK_TUI_CLOCK`), so a settled grid carries
# a literal `[jack] 00:00:00Z`.
_SPEAKER_USER = re.compile(r"^operator@jack \u276f \S")
_SPEAKER_JACK_LABEL = re.compile(r"^\[jack\] \S")
_SPEAKER_GUTTER = "\u2502 "
# The pre-#319 shapes this rule must REJECT. #319 replaced an arrow-style prose label with the
# `[jack]` header and the gutter, so a `jack ▸ …` / `Jack:` row is the shape that was retired.
# It is matched only to REPORT it as that defect — never to accept it.
_SPEAKER_ARROW_LABEL = re.compile(r"^\s*(?:jack|assistant|you)\s*(?:\u25b8|\u00bb|:)", re.I)


def _task_mark(status):
    """The glyph the renderer draws for `status` — the same fallback, not a copy of the tuple."""
    return _TASK_MARKS.get(status, _TASK_MARK_OTHER)


def _is_rule_row(row):
    """True when `row` is a RULE: a run of U+2500 long enough to be a border, nothing else."""
    body = row.strip()
    return len(body) >= _RULE_MIN and set(body) == {_RULE_CHAR}


def _opens_with_rule(row):
    """True when `row` BEGINS with a rule run — the shape that wraps a title between two rules.

    Distinct from `_is_rule_row` on purpose: a row cannot be all-rule glyphs and also carry the
    header, so judging "the rule wraps the title" needs this weaker test. A stray U+2500 in prose
    does not qualify, because the run must reach `_RULE_MIN` characters.
    """
    body = row.strip()
    n = len(body) - len(body.lstrip(_RULE_CHAR))
    return n >= _RULE_MIN


def check_header_not_fused(raw_rows):
    """Judge a RAW grid for U5's claim: no header text fuses into a rule. Returns `(ok, reason)`.

    The pre-fix shape was `jack──────…`: the transcript's top border carried the session title, so
    the title and a rule occupied ONE row. Judged as three independent properties, each with its own
    message, so a failure names the shape that actually appeared:

      * a header row carrying rule glyphs (the fused row itself);
      * a rule row carrying header text (the same defect seen from the other side);
      * a rule row DIRECTLY beneath the header (the border replaced the blank gap, which is the
        fusion one row early even when the glyphs have not yet met on one line).

    A grid with no header at all is refused rather than passed: a capture that never drew the
    header cannot witness U5, and silently returning True would make the witness vacuous.
    """
    headers = [i for i, r in enumerate(raw_rows) if r.startswith(_HEADER_PREFIX)]
    if not headers:
        return False, (f"no row starts with the identity header {_HEADER_PREFIX!r}: the header was "
                       "never drawn, so this capture cannot witness U5")
    fused = [i for i in headers if _RULE_CHAR in raw_rows[i]]
    if fused:
        return False, (f"header row(s) {fused!r} carry rule glyphs ({_RULE_CHAR!r}): the title is "
                       "fused into a rule, which is the U5 defect")
    buried = [i for i, r in enumerate(raw_rows)
              if _HEADER_PREFIX in r and _opens_with_rule(r)]
    if buried:
        return False, (f"rule row(s) {buried!r} wrap header text: the rule is drawn around the "
                       "title instead of standing alone")
    adjacent = [i for i in headers if i + 1 < len(raw_rows) and _is_rule_row(raw_rows[i + 1])]
    if adjacent:
        return False, (f"row(s) {[i + 1 for i in adjacent]!r} are a bare rule directly beneath the "
                       f"header row(s) {adjacent!r}: the gap between the header and the transcript "
                       "closed up, which is the fusion U5 removed")
    return True, ""


def check_reasoning_collapsed(raw_rows, reasoning=MOCK_THINKING):
    """Judge the RAW grid of a turn that streamed REASONING. Returns `(ok, reason)`.

    U1's claim is that reasoning is drawn as ONE collapsed pill rather than printed inline at full
    length. That is two properties, and the grid can be judged for both without a row count:

      * exactly ONE row matches the pill shape (zero = the block never rendered; two or more = a
        row per reasoning line, the pre-#358 flood);
      * NO row carries the reasoning text itself (the block was printed inline rather than folded
        away — the defect U1 is about), and no row opens with the expanded `⋯` prefix.

    The reasoning TEXT is the discriminator rather than a row count because the text is the thing
    the operator should not have to read: it is served by the mock, so a capture either contains it
    or does not, and that fact does not move with the fixture the way a row count does.
    """
    pills = [i for i, r in enumerate(raw_rows) if _THOUGHT_PILL.match(r)]
    if not pills:
        return False, ("no collapsed pill row (" + repr("\u25b8 thought ") + ") in the RAW grid: "
                       "the reasoning block never rendered, so this capture cannot witness U1")
    if len(pills) > 1:
        return False, (f"{len(pills)} pill rows at {pills!r}: one reasoning block must draw ONE "
                       "collapsed row, so this is the per-line flood U1 folded away")
    expanded = [i for i, r in enumerate(raw_rows) if r.startswith(_THOUGHT_EXPANDED)]
    if expanded:
        return False, (f"rows {expanded!r} open with the expanded prefix "
                       f"{_THOUGHT_EXPANDED!r}: the block is EXPANDED, not collapsed")
    # A distinctive leading slice of the served reasoning. Anchoring on the first ~20 characters
    # rather than the whole string keeps the rule working if the constant is ever lengthened (the
    # leading words are what make it identifiable), and a grid that folded the text into several
    # rows still matches on whichever row carries the opening words.
    probe = reasoning.strip()[:20]
    leaked = [i for i, r in enumerate(raw_rows) if probe and probe in r]
    if leaked:
        return False, (f"rows {leaked!r} carry the reasoning text itself ({probe!r}): the block was "
                       "printed inline instead of collapsed to its pill")
    return True, ""


def check_footer_names_mode(raw_rows):
    """Judge the RAW grid of a SETTLED turn for U4's bottom-chrome claim. Returns `(ok, reason)`.

    U4 replaced an unreadable bare token (`default`) with two worded facts: the mode chip names the
    permission mode in words, and the idle hint names the key that cycles it. Both are visible in a
    pty grid, so they are judgeable here — unlike the busy row's `esc to interrupt`, which a
    settled capture cannot carry (see the non-coverage in the provenance row).

    Judged as independent properties so each failure names its own cause:
      * the CHIP carries the worded label, not the bare token;
      * the FOOTER carries the drawn mode-cycle hint;
      * a chip reading exactly the BARE token is reported as the DEFECT U4 fixed, not as an
        absent composer — the two send a reader to different places.
    """
    chip = [r for r in raw_rows if r.rstrip().endswith(_MODE_CHIP_LABEL)]
    if not chip:
        bare = [i for i, r in enumerate(raw_rows)
                if re.search(r"\s" + _MODE_CHIP_BARE + r"\s*$", r)]
        if bare:
            return False, (f"rows {bare!r} end with the bare mode token {_MODE_CHIP_BARE!r}: the "
                           f"chip must name the mode in words ({_MODE_CHIP_LABEL!r}), which is the "
                           "defect U4 fixed")
        return False, (f"no row ends with the worded mode chip {_MODE_CHIP_LABEL!r}: the composer "
                       "row was never drawn, so this capture cannot witness U4")
    footer = [i for i, r in enumerate(raw_rows) if _FOOTER_MODE_KEY in r]
    if not footer:
        return False, (f"no row carries the mode-cycle hint {_FOOTER_MODE_KEY!r}: the idle footer "
                       "must advertise the live key that makes the chip actionable")
    return True, ""


def check_fail_reason(raw_rows, sentinel=MOCK_FAULT_SENTINEL, verdict="failed"):
    """Judge the RAW grid of a FAILED turn for U3's claim. Returns `(ok, reason)`.

    U3's claim is that a turn which did not end normally says WHY, and that the CAUSE REPLACES the
    bare verdict rather than sitting beside it. Both halves are judged, because either one alone is
    satisfiable by a render that leaves the operator no better off:

      * the cause (`sentinel`) must be DRAWN somewhere the operator reads; and
      * the bare verdict (`verdict`) must NOT be the failure text.

    The defect this rule exists to catch is precisely the generic `failed` drawn where a cause
    should be: the status-row handler resolves `detail` FIRST and only then falls back to
    `StopReason::footer()` (`crates/jack-tui/src/tui.rs:6988-6993`), so a bare verdict on a turn
    that carried a cause means the detail never arrived — the pre-fix shape `#290` measured.

    REGION. The cause can be painted at two depths, and both are read (see `_FAIL_NOTICE` for the
    measured geometry): the TRANSCRIPT notice rows (`[error] …` and its wrap continuations) and the
    STATUS ROW, the frame's LAST laid-out row. A rule reading only one of them would either miss a
    cause the operator can read from the status row or red on a cause the transcript legitimately
    carries in preference.

    Each refusal names its own cause, because they send a reader to different places:
      1. no failed-turn row drawn at all — the capture cannot witness U3;
      2. the bare verdict drawn as the failure text with no cause — the pre-fix DEFECT, and the arm
         that earns this rule;
      3. the cause drawn but CLIPPED past the pane — a cause the operator cannot read is not a
         cause;
      4. the sentinel absent entirely — a failure was named, but not this one.

    `sentinel` and `verdict` default to the gate's own constants so the self-test, the CI witness
    and the mock cannot drift; `verdict` is a default rather than a harness constant because it is
    the renderer's own word (`StopReason::footer`), not text the mock serves.
    """
    # The transcript half of the region. A short notice (`[error] provider: …`, one rendered row)
    # is short because the status row can carry it; a LONG one WRAPS, so its continuations are the
    # rows after it that are neither the next notice nor the frame's bottom chrome (a blank row or
    # a rule ends the pane). A continuation is a separate ROW, so the sentence is not contiguous in
    # any single one — see the join below.
    notice_rows = []
    for i, row in enumerate(raw_rows):
        if not row.startswith(_FAIL_NOTICE):
            continue
        notice_rows.append(i)
        for j in range(i + 1, len(raw_rows)):
            nxt = raw_rows[j]
            if not nxt.strip() or nxt.startswith("[") or _is_rule_row(nxt):
                break
            notice_rows.append(j)
    # The status row: the LAST laid-out row (`tui.rs:4494`), which raw rows keep even when blank.
    status = raw_rows[-1].strip() if raw_rows else ""
    status_rows = [len(raw_rows) - 1] if status else []

    # JOIN the region before matching, and on this specific fact: `Paragraph::wrap` breaks at WORD
    # boundaries, so a cause wrapped past the pane edge ends one row and resumes on the next with no
    # characters lost and no marker to say so. A rule that searched rows one at a time would report
    # that WRAP as a truncation — the exact false red `_FAULT_MIN_PREFIX` exists to avoid — because
    # the sentinel would straddle two rows and match in neither. Collapsing the whitespace run to a
    # single space reconstructs the phrase the moment the break landed on a space, and a genuine
    # CLIP still fails to reconstruct it because its tail is simply not on screen.
    def _join(idx):
        return " ".join(" ".join(raw_rows[i] for i in idx).split())

    notice_text = _join(notice_rows)
    status_text = _join(status_rows)
    if not notice_text and not status_text:
        # (1) No failed-turn row at all: neither depth of the region was painted.
        return False, ("no failed-turn row in the RAW grid: neither a transcript "
                       f"{_FAIL_NOTICE!r} notice nor a status row was drawn, so this capture "
                       "cannot witness U3")

    def _drawn(text):
        return bool(text) and sentinel in text

    # (2) The bare verdict as the failure text — the pre-fix defect, and the arm that earns this
    # rule. Compared against the status row's WHOLE text (`status == verdict`), not a substring:
    # the defect is the generic `failed` drawn INSTEAD of the cause, and a substring test would
    # also fire on a legitimate cause sentence containing the word (measured risk: the provider's
    # own prose is not ours to constrain). `StopReason::footer()`'s Error arm IS that one word.
    if status_text == verdict:
        if _drawn(notice_text):
            return False, (f"the status row is the bare verdict {verdict!r} while the cause sits "
                           f"in the transcript: the cause must REPLACE the verdict on the row that "
                           "ends the turn, not sit beside it where the operator must scroll")
        return False, (f"the status row is the bare verdict {verdict!r} and no row carries the "
                       f"cause ({sentinel!r}): the failure was reported as a verdict WORD, which "
                       "is the defect U3 fixed — the cause must replace it")

    if _drawn(status_text) or _drawn(notice_text):
        return True, ""

    # (3) The cause drawn but CLIPPED past the pane. A real cause cut off at the edge leaves its
    # OPENING WORDS on screen and its tail gone; that is a row-budget problem, and reporting it as
    # "absent" would send a reader to the capture instead of to the width.
    probe = sentinel[:_FAULT_MIN_PREFIX]
    if probe and (probe in notice_text or probe in status_text):
        return False, (f"the failed-turn rows carry the cause's opening words ({probe!r}) but not "
                       f"the whole sentinel ({sentinel!r}): the cause is TRUNCATED past the pane, "
                       "so the operator cannot read why the turn failed")

    # (4) Absent entirely: a failure WAS drawn, just not this one's cause.
    return False, (f"no row carries the cause {sentinel!r}: a failure was drawn, but not the "
                   "cause of THIS one, so the capture does not witness U3's reason")


def check_answer_newline_indent(raw_rows, sentinels):
    """Judge the RAW grid of a NEWLINE answer for U8's indent claim. Returns `(ok, reason)`.

    U8's done-when splits the answer from tool activity and indents its wrap. The FOLD half is
    judged on `MOCK_REPLY_LONG` (one paragraph, no interior newline); this is the other half — a
    message with real newlines must render one answer row per logical line, each opening with the
    answer gutter, rather than one row carrying everything or continuations flushing to column 0.

    `sentinels` is the ordered per-line token list the mock actually served, read from
    `MOCK_REPLY_LINES` by the caller rather than copied, so this rule cannot drift from the text.

    Judged as independent properties so each failure names its own cause:
      * a SINGLE gutter row carrying every sentinel is the renderer that DROPPED the message's
        newlines — a distinct defect from an unindented continuation, and worth its own message;
      * one row per logical line, each carrying its OWN sentinel in order;
      * no row carrying a sentinel at column 0 — the flush-left shape the indent removes;
      * an absent gutter run means the answer block was never drawn, so this capture cannot
        witness the claim at all (a capture defect, not a renderer regression).
    """
    if not sentinels or len(sentinels) < 2:
        return False, (f"the reply served {len(sentinels)} line(s): a one-line answer cannot witness "
                       "an indent produced by a message newline")
    speaker = [i for i, r in enumerate(raw_rows) if r.startswith(_SPEAKER_JACK)]
    if not speaker:
        return False, (f"no {_SPEAKER_JACK!r} speaker row in the raw grid: the answer block was "
                       "never drawn, so this capture cannot witness the newline indent")
    block = []
    for r in raw_rows[speaker[0] + 1:]:
        if not r.startswith(_ANSWER_GUTTER):
            break
        block.append(r)
    if not block:
        return False, (f"no row after the first {_SPEAKER_JACK!r} row opens with the answer gutter "
                       f"{_ANSWER_GUTTER!r}: the answer was not drawn, so this capture cannot "
                       "witness U8's indent")
    carried = [tok for tok in sentinels if any(tok in row for row in block)]
    if len(block) == 1 and len(carried) > 1:
        return False, (f"ONE gutter row carries {len(carried)} sentinels ({', '.join(carried)}): "
                       "the renderer dropped the message's interior newlines and drew the whole "
                       "answer on one row, which is the defect U8's indent is about")
    if len(block) != len(sentinels):
        return False, (f"the answer occupies {len(block)} gutter row(s), expected exactly "
                       f"{len(sentinels)} (one per logical line of the message): "
                       f"{[r[:40] for r in block]!r}")
    for n, (row, tok) in enumerate(zip(block, sentinels)):
        if tok not in row:
            return False, (f"gutter row {n} does not carry its own sentinel {tok!r}: "
                           f"{row[:48]!r}")
    flush = [r for r in raw_rows
             if r.strip() and not r.startswith(_ANSWER_GUTTER)
             and any(t in r for t in sentinels)]
    if flush:
        return False, ("a reply row starts at column 0 instead of under the answer gutter "
                       f"{_ANSWER_GUTTER!r}: {[r[:48] for r in flush]!r}")
    return True, ""


def check_word_wrap(raw_rows, text=None, budget=MOCK_WORD_BUDGET_WIDE, lead=MOCK_WORD_LEAD):
    """Judge the RAW grid of a folded answer for #584's WORD-BOUNDARY claim. `(ok, reason)`.

    The defect this names: the answer fold cut at whatever character the column budget reached, so
    a long answer broke mid-token (`infere/nce`, `returne/d`, `fro/m`) and the operator read the
    tail of a word with its beginning on the row above.

    WHY THE RECONSTRUCTION IS THE TEST, and not the row widths: a mid-word cut NEVER exceeds the
    budget either — it stops exactly ON it — so "every row fits" passes the defect and is worth
    nothing. What separates the two is what happens at the JOIN: a fold that breaks at a space, and
    strips nothing but that space, leaves each row the exact text at its own offset, so joining the
    rows with one space reproduces the served message. A cut inside a token destroys that identity
    at the very first split token. So the rule walks the rows against the message: each row must be
    the message's text at the running offset, and the character after it must be a space.

    Checked as independent properties so each failure names its own cause:
      * no answer block drawn — a capture defect, not a renderer regression;
      * ONE row — text longer than the budget cannot have folded, so this capture cannot witness a
        wrap at all (the vacuous-green shape: a capture that looks like evidence and is not);
      * a row wider than the budget — the fold stopped short, or the pane was narrower than assumed;
      * a join that lands inside a token — the defect, reported with the split in view.

    `text` defaults to the served `MOCK_REPLY_WORDS`; the caller passes it explicitly when judging a
    capture recorded at the narrow budget so the failure messages carry the same text the mock used.
    """
    if text is None:
        text = MOCK_REPLY_WORDS
    if not text:
        return False, "the rule was given no message text to reconstruct"
    want = " ".join(text.split())
    if not lead or not want.startswith(lead):
        return False, (f"the message does not open with the settle token {lead!r}: this rule reads a "
                       "row the submit detector waited for, and this one is not it")
    speaker = [i for i, r in enumerate(raw_rows) if r.startswith(_SPEAKER_JACK)]
    if not speaker:
        return False, (f"no {_SPEAKER_JACK!r} speaker row in the raw grid: the answer block was "
                       "never drawn, so this capture cannot witness the fold")
    block = []
    for r in raw_rows[speaker[0] + 1:]:
        if not r.startswith(_ANSWER_GUTTER):
            break
        block.append(r)
    if not block:
        return False, (f"no row after the first {_SPEAKER_JACK!r} row opens with the answer gutter "
                       f"{_ANSWER_GUTTER!r}: the answer was not drawn, so this capture cannot "
                       "witness the fold")
    # Trailing padding and a trailing blank row are the grid's, not the fold's: strip the gutter,
    # then right-strip each row so a fold that broke at a space is judged on its text. A fold that
    # broke INSIDE a token survives this unchanged — that is the point.
    rows = [r[len(_ANSWER_GUTTER):].rstrip() for r in block]
    while rows and not rows[-1].strip():
        rows.pop()
    if not rows:
        return False, ("every answer row is blank: the block was drawn empty, so this capture "
                       "cannot witness the fold")
    if len(rows) < 2:
        return False, (f"the answer occupies ONE row of {len(want)} character(s) at a budget of "
                       f"{budget}: it cannot have folded, so this capture cannot witness a wrap")
    over = [(n, len(p)) for n, p in enumerate(rows) if len(p) > budget]
    if over:
        return False, (f"row(s) wider than the {budget}-character budget: {over[:4]} — the fold "
                       "stopped short of the budget, or the pane is not the width this capture "
                       "claims")
    cur = 0
    for n, row in enumerate(rows):
        piece = row.strip()
        if want[cur:cur + len(piece)] != piece:
            return False, (f"row {n} does not continue the message at offset {cur}: it reads "
                           f"{piece[:32]!r} where the message has {want[cur:cur + 32]!r} — the "
                           "rows are not a partition of the served text")
        cur += len(piece)
        if cur >= len(want):
            break
        if want[cur:cur + 1] != " ":
            return False, (f"row {n} ends MID-WORD at offset {cur}: "
                           f"...{want[max(0, cur - 14):cur]}|{want[cur:cur + 14]}... — a "
                           f"word-boundary fold would have broken at the space before that token; "
                           "this is the defect #584 is about")
        cur += 1
    return True, ""


def _words_midword_cuts(text, budget):
    """Offsets a fixed `budget`-character cut lands on, while text remains past the budget.

    The needle for the self-test's degeneracy arm: a mid-word fold cuts at EVERY one of these, so
    the scenario discriminates at `budget` only if at least one of them falls inside a token. If
    every cut happened to land on a space, the old defect would have LOOKED correct on this text
    and the capture would be a green with nothing behind it.
    """
    out, i = [], 0
    while len(text) - i > budget:
        i += budget
        out.append(i)
    return [o for o in out if text[o - 1] != " " and text[o] != " "]


def _has_markdown_marker(text):
    """Whether `text` would trip the renderer's plain-text fast-path guard (T-28).

    A PYTHON MIRROR of `has_markdown_syntax` (`crates/jack-tui/src/tui.rs:6027`), kept here because
    this gate is Python and cannot call the Rust guard. It mirrors the guard's marker CLASSES, not
    its exact predicate: the real guard is deliberately over-inclusive (a false "yes" only forgoes
    the fast path, never a false "no" that would draw a marker as prose), and the same holds here —
    a false "yes" can only make a scenario arm skip, never make the renderer look correct when it
    is not.

    Used by the self-test to assert that `MOCK_REPLY_MARKED` really does take the general path while
    its two siblings really do not. That is the one way the markdown scenario can be worthless while
    looking correct: a marker-free body would silently re-witness the fast path.
    """
    for line in text.split("\n"):
        t = line.strip()
        if t.startswith("#") or t.startswith("- ") or t.startswith("* ") or t.startswith("> ") \
                or t.startswith("```") or t.startswith("|"):
            return True
        if any(m in line for m in ("**", "`", "](")):
            return True
    return False


def check_markdown_answer(raw_rows, heading=MOCK_MARK_HEADING, bullet=MOCK_MARK_BULLET):
    """Judge the RAW grid of a MARKDOWN answer for U8's styling claim. Returns `(ok, reason)`.

    The other two answer scenarios are marker-free by design, so `has_markdown_syntax` answers "no"
    for them and the renderer takes its plain-text fast path — which draws every line exactly as it
    arrived. Every committed answer grid is therefore silent about the GENERAL path, and that is the
    shape three provenance fragments still list as uncovered (`295-u8-answer.md`,
    `295-u8-capture.md`, `295-u8-newline-capture.md`).

    This rule reads a frame whose message carried a `##` heading and a `- ` list item. Both markers
    are transformed by the general path and both transformations survive into a monochrome grid, so
    the grid can tell the two paths apart WITHOUT colour:
      * a heading DROPS its hashes and keeps its text (`crates/jack-tui/src/tui.rs:6274-6282`), so a
        row still carrying `## ` is the fast path having drawn the marker verbatim;
      * a list item's `- ` REPLACES with a bullet glyph (`:5995-5998`), so a row carrying the bullet
        text without that glyph is, again, the marker drawn as prose.

    `heading`/`bullet` are read from `MOCK_MARK_HEADING`/`MOCK_MARK_BULLET` by the caller rather than
    copied, so this rule cannot drift from the text the mock serves.
    """
    if not heading or not bullet:
        return False, "the rule was given no heading/bullet text to look for"
    speaker = [i for i, r in enumerate(raw_rows) if r.startswith(_SPEAKER_JACK)]
    if not speaker:
        return False, (f"no {_SPEAKER_JACK!r} speaker row in the raw grid: the answer block was "
                       "never drawn, so this capture cannot witness markdown styling")
    block = []
    for r in raw_rows[speaker[0] + 1:]:
        if not r.startswith(_ANSWER_GUTTER):
            break
        block.append(r)
    if not block:
        return False, (f"no row after the first {_SPEAKER_JACK!r} row opens with the answer gutter "
                       f"{_ANSWER_GUTTER!r}: the answer was not drawn, so this capture cannot "
                       "witness markdown styling")
    joined = " ".join(block)
    if heading not in joined:
        return False, (f"the heading text {heading!r} is absent from the answer block: the general "
                       f"path keeps a heading's TEXT and drops only its marker, so its absence "
                       f"means the heading line was not drawn at all: {[r[:48] for r in block]!r}")
    if bullet not in joined:
        return False, (f"the list-item text {bullet!r} is absent from the answer block: the general "
                       f"path keeps an item's TEXT and swaps only its marker, so its absence means "
                       f"the item line was not drawn at all: {[r[:48] for r in block]!r}")
    # The marker still drawn verbatim IS the fast path. Both tests are on the marker immediately
    # before its own text, so ordinary prose containing `##` or a hyphen cannot trip them.
    literal_head = [r for r in block if "##" in r.split(heading)[0][-4:]]
    if literal_head:
        return False, (f"a heading's `##` marker is drawn verbatim before {heading!r}: the "
                       "plain-text fast path ran over marked text, so the general path never "
                       f"lexed it and the marker became prose: {[r[:48] for r in literal_head]!r}")
    marker = "- " + bullet
    literal_item = [r for r in block if marker in r]
    if literal_item:
        return False, (f"a list item's `- ` marker is drawn verbatim before {bullet!r}: the "
                       "plain-text fast path ran over marked text, so the bullet glyph was never "
                       f"substituted: {[r[:48] for r in literal_item]!r}")
    # The glyph must sit on the row that carries the bullet text — the substitution is per-line, so a
    # glyph elsewhere in the block is a different line's, not evidence for this one.
    bullet_rows = [r for r in block if bullet in r]
    if not any(MOCK_MARK_BULLET_GLYPH in r for r in bullet_rows):
        return False, (f"no row carrying {bullet!r} carries the bullet glyph "
                       f"{MOCK_MARK_BULLET_GLYPH!r}: the general path replaces a list marker with "
                       f"that glyph, so its absence means the fast path drew the marker as prose: "
                       f"{[r[:48] for r in bullet_rows]!r}")
    return True, ""


def check_paragraph_break(raw_rows, before=MOCK_PARA_LEAD, after=MOCK_PARA_AFTER):
    """Judge the RAW grid of an answer with an INTERIOR BLANK LINE for U8's third row shape.

    `docs/provenance/tui/295-u8-markdown-capture.md` lists this shape word for word under
    non-coverage: "blank interior lines (a paragraph break renders as a bar with no text and is a
    third shape again)". It is the third kind of answer row, distinct from both shapes the sibling
    rules judge: an ordinary text row (`check_markdown_answer`, `check_answer_newline_indent`) is a
    gutter followed by text, and a fence body (`check_fence_answer`) is a gutter followed by an
    indent. A paragraph break is a gutter followed by NOTHING.

    The renderer is already correct here (both paths emit `Line::from("")`,
    `crates/jack-tui/src/tui.rs:5911-5915` and `:5993-5994`, and `render_assistant` gutter-prefixes
    every row including that one, `:2666`, `:78`), so this rule is a WITNESS, not a fix: it exists
    because the shape was unwitnessed, and a renderer that later punched a hole in the mark would
    otherwise change it silently.

    `before`/`after` are read from `MOCK_PARA_LEAD`/`MOCK_PARA_AFTER` by the caller rather than
    copied, so this rule cannot drift from the text the mock serves.

    ADJACENCY IS THE WHOLE CLAIM, and it is judged on the FIRST CONTIGUOUS GUTTER RUN only. Every
    committed 160x40 capture draws the answer block TWICE (two `[jack]` rows, two identical blocks),
    so a whole-file count of bars would red on a correct render -- the same measured lesson as
    `check_answer_newline_indent`. A bar must therefore sit INSIDE the first run with at least one
    text row before it and at least one after it.

    Judged as independent properties, each with its own message, so a failure names the shape that
    actually appeared rather than a row count:
      * the message's two paragraphs drawn as ADJACENT rows -- the break COLLAPSED, which is what a
        renderer that swallowed a blank line produces;
      * a fully blank row with NO gutter SPLITTING the block -- the hole in the mark, the defect
        this rule exists to catch and the one most likely to be mistaken for a fix;
      * text drawn ON the break row -- the break is drawn but not bare, so it is a paragraph, not
        a break;
      * a bare bar at the HEAD or the TAIL of the run -- that is the mark's edge, not an interior
        break, and accepting it would pass a frame whose break is not interior at all;
      * no answer block at all, and
      * the after-sentinel never drawn -- capture defects both, reported as such rather than as
        renderer regressions, because a capture that never drew the second paragraph cannot witness
        the shape between the two.
    """
    if not before or not after:
        return False, "the rule was given no before/after paragraph text to look for"
    speaker = [i for i, r in enumerate(raw_rows) if r.startswith(_SPEAKER_JACK)]
    if not speaker:
        return False, (f"no {_SPEAKER_JACK!r} speaker row in the raw grid: the answer block was "
                       "never drawn, so this capture cannot witness a paragraph break")
    # The FIRST CONTIGUOUS GUTTER RUN after the first speaker row. `run_end` is the index of the
    # first row that does NOT open with the gutter, i.e. where the run stops.
    run = []
    for i in range(speaker[0] + 1, len(raw_rows)):
        if not raw_rows[i].startswith(_ANSWER_GUTTER):
            break
        run.append(raw_rows[i])
    run_end = speaker[0] + 1 + len(run)
    if not run:
        return False, (f"no row after the first {_SPEAKER_JACK!r} row opens with the answer gutter "
                       f"{_ANSWER_GUTTER!r}: the answer was not drawn, so this capture cannot "
                       "witness a paragraph break")
    # Raw rows are 160-wide SPACE-PADDED, so a bare bar row is `│ ` followed by the pad, not the two
    # glyphs alone. Compare with the padding stripped, which is what makes "bare" mean "no text".
    bar = _ANSWER_GUTTER.rstrip()
    is_text = [bool(r.rstrip() != bar) for r in run]
    lead = [n for n, r in enumerate(run) if before in r]
    tail = [n for n, r in enumerate(run) if after in r]
    # THE HOLE. A contiguously-collected run cannot contain a fully blank row by construction, so a
    # hole shows up as the thing that ENDS the run early -- and the tell is that a gutter row
    # resumes AFTER it, i.e. the block was split in two rather than finished. Judge that first: on
    # the pre-fix shape the two halves would otherwise read as a short block and a second block,
    # and a rule that only counted bars in the first half would call it a missing break.
    if run_end < len(raw_rows) and not raw_rows[run_end].strip():
        nxt = run_end + 1
        if nxt < len(raw_rows) and raw_rows[nxt].startswith(_ANSWER_GUTTER):
            return False, (f"row {run_end} is a fully blank row with NO answer gutter, and the "
                           f"block resumes at row {nxt}: the paragraph break punched a HOLE in the "
                           "mark, which is the defect this rule exists to catch -- the break must "
                           "be drawn as a bar carrying no text, not as an absent row")
    if not tail:
        return False, (f"the after-sentinel {after!r} is absent from the first answer block: the "
                       "second paragraph was never drawn, so this capture cannot witness the break "
                       f"between the two: {[r[:48] for r in run]!r}")
    if not lead:
        return False, (f"the before-sentinel {before!r} is absent from the first answer block: the "
                       "first paragraph was never drawn, so the row order the break sits in cannot "
                       f"be judged: {[r[:48] for r in run]!r}")
    # A break row is one that OPENS with the gutter, carries no text of its own, and sits between
    # the two paragraphs. TEXT ON THAT ROW is a distinct defect: the blank line was drawn, but a
    # paragraph's text was drawn ON it rather than kept off it. The scenario's two paragraphs are
    # one row each (`MOCK_REPLY_LINE_MAX` < `ROW_WRAP`, asserted in `--self-test`), so any TEXT row
    # strictly between the FIRST paragraph row and the LAST after-paragraph row is text occupying
    # the break's slot. That is precisely the shape to reject, and it is why the fix for it is a
    # BARE bar in the same position. Checked BEFORE the bare-bar arm, or a texted break row would be
    # reported as a MISSING bar rather than as a bar that is not bare.
    merged = [n for n in range(lead[0] + 1, tail[-1])
              if is_text[n] and n not in lead]
    if merged:
        return False, (f"row(s) {merged!r} carry text strictly BETWEEN the two paragraphs: the "
                       "break is drawn but not bare, so the renderer merged a paragraph onto the "
                       "break row instead of keeping it a bar carrying no text: "
                       f"{[run[n][:48] for n in merged]!r}")
    bare = [n for n in range(len(run)) if not is_text[n]]
    if not bare:
        # No bare bar at all. If the two paragraphs are simply adjacent, the break COLLAPSED -- name
        # that, rather than reporting a missing bar, because the operator's next question is whether
        # the message's blank line survived at all.
        for i in lead:
            if i + 1 in tail:
                return False, (f"the two paragraphs are drawn as ADJACENT rows ({i} and {i + 1}): "
                               "the message's blank line was DROPPED entirely, so there is no bar "
                               "between them at all")
        return False, (f"no bare bar ({bar!r}) in the first answer block: a paragraph break must be "
                       "drawn as the answer gutter with no text after it, so its absence means the "
                       f"blank line was never rendered: {[r[:48] for r in run]!r}")
    # From here a bare bar exists. It must be INTERIOR: a bar at the head or the tail of the run is
    # the mark's own EDGE -- the block's first or last row -- not a break between two paragraphs.
    texted = [n for n in range(len(run)) if is_text[n]]
    interior = [n for n in bare
                if any(t < n for t in texted) and any(t > n for t in texted)]
    if not interior:
        edge = [n for n in bare if n == 0 or n == len(run) - 1]
        if edge:
            return False, (f"the bare bar sits at row(s) {edge!r} of a {len(run)}-row answer block, "
                           "which is the mark's EDGE: a bar at the head or the tail is not an "
                           "interior paragraph break, and accepting it would pass a frame whose "
                           "blank line never landed between two paragraphs")
        return False, (f"bare bar row(s) {bare!r} have no text row on BOTH sides of them inside the "
                       f"answer block: a paragraph break needs a paragraph BEFORE and AFTER it, and "
                       f"this block has text only at {texted!r}")
    # ORDER: the break must sit BETWEEN the paragraphs, not merely somewhere in the block.
    if not any(lead[0] < n < tail[-1] for n in interior):
        return False, (f"the bare bar row(s) {interior!r} do not sit BETWEEN the first paragraph "
                       f"(row {lead[0]}) and the last (row {tail[-1]}): the bar is outside the span "
                       "the break belongs in, so the row order is not the one a paragraph break "
                       "produces")
    return True, ""


def check_fence_answer(raw_rows, body=MOCK_FENCE_BODY, indent=MOCK_CODE_INDENT,
                       marker=MOCK_FENCE_MARKER):
    """Judge the RAW grid of a FENCED-CODE answer for U8's remaining marker. Returns `(ok, reason)`.

    The heading and list-item scenarios (`check_markdown_answer`) both REWRITE a marker and draw the
    text in place, so their evidence is "the marker is gone". A fence is different in kind: the
    general path drops both ``` markers entirely, suppresses the inline rules over the body, and
    draws each body line behind `CODE_INDENT` (`crates/jack-tui/src/tui.rs:5927-5946`, `:6311-6318`).
    The indent is therefore the observable — and it is a MEASURED offset, compared against an
    ordinary answer line in the same block, not an absolute column, because the answer gutter's own
    width is not this rule's business.

    A body drawn at the same column as ordinary answer text is the fast path having treated the
    fence as three prose lines, which is exactly what this scenario exists to catch. A body drawn
    indented WHILE the ``` marker is still visible is the opposite defect: a fence that was lexed but
    whose markers leaked into the render.

    `body`/`indent`/`marker` are read from the module constants by the caller rather than copied, so
    this rule cannot drift from the text the mock serves or from `CODE_INDENT`.
    """
    if not body or not indent or not marker:
        return False, "the rule was given no body/indent/marker to look for"
    speaker = [i for i, r in enumerate(raw_rows) if r.startswith(_SPEAKER_JACK)]
    if not speaker:
        return False, (f"no {_SPEAKER_JACK!r} speaker row in the raw grid: the answer block was "
                       "never drawn, so this capture cannot witness a fence")
    block = []
    for r in raw_rows[speaker[0] + 1:]:
        if not r.startswith(_ANSWER_GUTTER):
            break
        block.append(r)
    if not block:
        return False, (f"no row after the first {_SPEAKER_JACK!r} row opens with the answer gutter "
                       f"{_ANSWER_GUTTER!r}: the answer was not drawn, so this capture cannot "
                       "witness a fence")
    body_rows = [r for r in block if body in r]
    if not body_rows:
        return False, (f"the fence body token {body!r} is absent from the answer block: the body is "
                       f"drawn verbatim once lexed, so its absence means the fence line was not "
                       f"drawn at all: {[r[:48] for r in block]!r}")
    # The markers must be GONE. A ``` anywhere in the block is the fence markers having leaked into
    # the render, which is the inverse of the fast path and equally wrong.
    leaked = [r for r in block if marker in r]
    if leaked:
        return False, (f"the fence marker {marker!r} is drawn in the answer block: the general path "
                       f"drops both markers, so a visible one means the fence leaked into the "
                       f"render: {[r[:48] for r in leaked]!r}")
    # The measured claim: the body row sits further in than the first ordinary answer line of the
    # block. Comparing ROW TO ROW keeps the gutter's own width out of it.
    lead = [r for r in block if r.strip() and body not in r]
    if not lead:
        return False, ("the answer block carries no ordinary line to measure the body against: an "
                       "offset needs a reference column, so this grid cannot witness the indent")
    ref = lead[0]
    # Measure the indent AFTER the answer gutter, not from the raw row start. `_ANSWER_GUTTER` is
    # "│ " — U+2502 is not whitespace, so `lstrip()` does not remove it. Measuring from the raw
    # start would put every row at column 0 and make the offset silently 0 for both sides, which is
    # precisely the vacuous comparison this rule exists to avoid (caught by `--self-test`).
    def _indent_after_gutter(row):
        return len(row[len(_ANSWER_GUTTER):]) - len(row[len(_ANSWER_GUTTER):].lstrip())

    ref_col = _indent_after_gutter(ref)
    body_col = _indent_after_gutter(body_rows[0])
    want = ref_col + len(indent)
    if body_col != want:
        return False, (f"the fence body is drawn {body_col} column(s) past the answer gutter, "
                       f"expected {want} (an ordinary answer line at {ref_col}, plus the "
                       f"{len(indent)}-character CODE_INDENT {indent!r}): " +
                       ("an unindented body is the plain-text fast path drawing the fence as prose"
                        if body_col <= ref_col else
                        "the body is indented by the wrong amount"))
    return True, ""


def check_quote_answer(raw_rows, body=MOCK_QUOTE_BODY, leadin=MOCK_QUOTE_LEADIN):
    """Judge the RAW grid of a BLOCK-QUOTE answer for U8's last block construct. Returns `(ok, reason)`.

    A quote transforms its marker differently from every sibling scenario, and that difference is the
    whole claim. A heading drops its `##`, a list item swaps `- ` for a bullet, and a fence drops both
    ``` and indents the body — in all three the text stays put and the marker vanishes. A quote keeps
    a glyph in the marker's place: `blockquote_text` strips the `>` (`tui.rs:6349-6353`) and the
    general path draws a `│ ` lead-in in FRONT of the text (`tui.rs:6005-6013`). So the observable is
    a marker that BECAME A GLYPH, which a monochrome grid shows directly and none of the three
    sibling scenarios tests.

    The hazard that makes this worth its own rule rather than a column check: the lead-in is `│ `,
    byte-for-byte the answer gutter. "Columns past the gutter" would land a quoted row on the SAME
    offset a fence body occupies, and a rule that counted `│ ` runs or measured an offset would
    confuse a quote with an ordinary row or with a fence body. So the lead-in is required
    SPECIFICALLY — a second `│ ` immediately after the gutter — and is never inferred from a column.

    Judged as independent properties so each failure names its own cause:
      * no speaker row or no gutter block means the capture cannot witness anything, and is refused
        rather than passed;
      * the body token missing means the quote line was never drawn;
      * the token drawn WITHOUT the lead-in means the quote was rendered as an ordinary line — the
        marker was consumed but its glyph never synthesised;
      * a surviving `> ` means the marker leaked through, the inverse defect;
      * the lead-in on an ORDINARY answer row means it is drawn unconditionally, so its presence on
        the quoted row proves nothing about the quote being recognised.

    Deliberate non-coverage: the lead-in's DIM styling (`Token::DimDetail`) is not asserted — a pty
    grid is monochrome, so only the glyph is observable.
    """
    if not body or not leadin:
        return False, "the rule was given no body/lead-in to look for"
    speaker = [i for i, r in enumerate(raw_rows) if r.startswith(_SPEAKER_JACK)]
    if not speaker:
        return False, (f"no {_SPEAKER_JACK!r} speaker row in the raw grid: the answer block was "
                       "never drawn, so this capture cannot witness a quote")
    block = []
    for r in raw_rows[speaker[0] + 1:]:
        if not r.startswith(_ANSWER_GUTTER):
            break
        block.append(r)
    if not block:
        return False, (f"no row after the first {_SPEAKER_JACK!r} row opens with the answer gutter "
                       f"{_ANSWER_GUTTER!r}: the answer was not drawn, so this capture cannot "
                       "witness a quote")
    quoted = [r for r in block if body in r]
    if not quoted:
        return False, (f"the quote body token {body!r} is absent from the answer block: the quoted "
                       f"text is drawn verbatim, so its absence means the quote line was not drawn "
                       f"at all: {[r[:48] for r in block]!r}")
    # The marker must have become a glyph: gutter THEN lead-in THEN text.
    want_prefix = _ANSWER_GUTTER + leadin
    on_quote_row = [r for r in quoted if r.startswith(want_prefix)]
    if not on_quote_row:
        return False, (f"the quoted line is drawn without its {leadin!r} lead-in directly after the "
                       f"answer gutter: a quote replaces its marker with that glyph, so a row "
                       f"carrying the text but not the glyph means the quote was drawn as an "
                       f"ordinary line: {[r[:48] for r in quoted]!r}")
    # The `> ` marker must be GONE.
    leaked = [r for r in block if r[len(_ANSWER_GUTTER):].lstrip().startswith(">")]
    if leaked:
        return False, (f"the quote marker '>' is drawn in the answer block: the general path strips "
                       f"it and substitutes {leadin!r}, so a visible '>' means the marker leaked "
                       f"into the render: {[r[:48] for r in leaked]!r}")
    # The lead-in must be SPECIFIC to the quoted row, or it is evidence of nothing.
    ordinary = [r for r in block if body not in r and r.strip()]
    if not ordinary:
        return False, ("the answer block carries no ordinary line against which to test the "
                       "lead-in's specificity: this grid cannot tell a quoted row from every row")
    over = [r for r in ordinary if r.startswith(want_prefix)]
    if over:
        return False, (f"an ordinary answer row also opens with {leadin!r}: the lead-in is drawn "
                       f"unconditionally, so its presence on the quoted row cannot show that the "
                       f"quote was recognised: {[r[:48] for r in over]!r}")
    return True, ""


def check_task_list(raw_rows, items=MOCK_TASK_ITEMS):
    """Judge the RAW grid of an opened task panel for U7's claim. Returns `(ok, reason)`.

    U7's done-when is "task list shown when the model uses tasks". This reads the frame the
    `ctrl-t` step produced and requires the PANEL, not merely the words: the square-cornered box,
    the title carrying the item COUNT, and one body row per item prefixed with that item's own
    status mark. `items` is read from `MOCK_TASK_ITEMS` by the caller rather than copied, so this
    rule cannot drift from the checklist the mock actually served.

    Judged as independent properties so each failure names its own cause:
      * a composer prompt `❯` on screen means the panel does not own the frame — it returns before
        any chat row is painted (`tui.rs:4409`), so a prompt is the CONVERSATION and the keypress
        was ignored, which is the pre-U7 mutant;
      * rounded corners are some other overlay, not this panel;
      * a title whose count disagrees with the items served is a STALE list;
      * an item whose row is missing its mark, or whose marks have all collapsed to one glyph, is
        the status-mapping defect — the three marks are the whole answer to "what is still open?";
      * no title at all means this capture cannot witness the claim (a capture defect, not a
        renderer regression), and it is refused rather than passed.

    Deliberate non-coverage: the close hint after the count is NOT asserted. It is derived from the
    live keymap table (T-50), so a rebound `toggle-task-list` changes it, and no capture exercises a
    rebound — the same stance U1 takes for the reasoning span. Colour is not asserted either: a pty
    grid is monochrome.
    """
    if not items:
        return False, "the caller served no task items: an empty checklist cannot witness U7"
    prompt = [r for r in raw_rows if "\u276f" in r]
    if prompt:
        return False, (f"the composer prompt \u276f is on screen while the panel was expected: the "
                       f"panel owns the frame, so this is the conversation and the keypress was "
                       f"ignored — {[r[:48] for r in prompt][:2]!r}")
    rounded = [c for c in _TASK_ROUND_CORNERS if any(c in r for r in raw_rows)]
    if rounded:
        return False, (f"rounded corner(s) {rounded!r} in the grid: that is the overlay shape, and "
                       "the task list is drawn as a full-frame view with square corners \u250c\u2514")
    titled = [r for r in raw_rows if _TASK_TITLE.match(r)]
    if not titled:
        seen = [r for r in raw_rows if _TASK_TITLE_TEXT in r]
        if seen:
            return False, ("the `task list` title is drawn but not flush against the square top "
                           f"border \u250c: {[r[:48] for r in seen][:2]!r}")
        return False, ("no `task list \u00b7 N` title row in the raw grid: the frame is not the "
                       "task panel, so this capture cannot witness U7 at all")
    count = int(_TASK_TITLE.match(titled[0]).group(1))
    if count != len(items):
        return False, (f"the panel title claims {count} item(s) but {len(items)} were served: a "
                       "stale list, not the one the model just wrote")
    for item in items:
        want = _task_mark(item.get("status"))
        content = item.get("content", "")
        if not any(want + " " + content in r for r in raw_rows):
            bare = [r for r in raw_rows if content and content in r]
            if bare:
                return False, (f"the status mapping collapsed: expected {want + ' ' + content!r}, "
                               f"the grid carries {[r.strip()[:48] for r in bare][:2]!r}")
            return False, (f"the open task list is missing {content!r} entirely: the panel drew "
                           f"{count} row(s) and this item is not one of them")
    if not any(r.strip().startswith("\u2514") for r in raw_rows):
        return False, "the panel box is never closed: no bottom \u2514 border row in the grid"
    return True, ""


def check_speaker_identity(raw_rows, reply=MOCK_REPLY):
    """Judge the RAW grid of a settled turn for #319's claim. Returns `(ok, reason)`.

    #319's done-when is that it is obvious WHICH TURN IS WHOSE. The design answers that with a
    SHAPE per speaker and the hue only as a second signal (`docs/spec/tui/speaker-identity.md`
    §1), which is exactly why a monochrome pty grid can grade the claim: the shapes survive
    normalisation and this rule reads them.

    Judged as independent properties, so each failure names its own cause:
      * the TYPIST's turn is a command on a prompt wordmark (`operator@jack ❯ <text>`), not a bare
        echo of what was typed — a bare echo is the pre-#319 reading where the two turns looked
        alike;
      * Jack's reply opens with its own HEADER (`[jack] <clock>`) and every row of it hangs on the
        GUTTER (`│ `), so the block has one straight left edge;
      * the two speakers carry DISJOINT marks: no reply row wears the user's prompt and no user row
        wears the gutter. Two turns that share a mark are the defect #319 names, whatever the
        colours are;
      * the retired ARROW label (`jack ▸ …`) is reported as that defect rather than as an absent
        header, because "the old shape is back" and "nothing was drawn" send a reader to different
        places.

    Jack-side ONLY. The reference draws its typist as `you ▸ <text>`, so running this on a
    reference grid would report the pre-#319 defect for a correct reference render — the check is
    bound to the Jack chain for that reason, the same way U4's footer rule is.

    Deliberate scope, stated rather than implied: COLOUR is not asserted HERE. This rule reads the
    RAW grid text, and every committed grid is `screen.display` — the recorder's text, which carries
    no SGR, and whose `.raw.txt` sidecars carry zero ESC bytes. So the palette, the `UserBand`
    background and the dark/light pair are invisible to THIS function, and it grades the shape half.

    The hue half is graded by `check_speaker_colour` below, which reads the separate
    `<step>.attrs.json` sidecar the capture path now writes beside each grid. That sidecar exists
    because the limit was the RECORDER, not the harness: measured on a real `pyte.Screen`, feeding
    `48;5;236` / `38;2;255;0;0` leaves `screen.display` plain (SGR dropped) while `screen.buffer`
    keeps `bg='303030'` and `fg='ff0000'`. Any capture recorded BEFORE that sidecar existed still
    carries no palette, and the colour rule reports such a frame as UNWITNESSED rather than
    passing it. Two rules, two sidecars, neither standing in for the other.
    """
    user = [i for i, r in enumerate(raw_rows) if _SPEAKER_USER.match(r)]
    arrow = [i for i, r in enumerate(raw_rows) if _SPEAKER_ARROW_LABEL.match(r)]
    # Refuse the retired shape FIRST: when the arrow label is present the header is also missing,
    # and reporting "no [jack] header" would hide the actual regression (a rollback to #319's
    # predecessor) behind a missing-detail message.
    if arrow:
        return False, (f"rows {arrow!r} carry an arrow-style speaker label "
                       f"{[raw_rows[i].strip()[:40] for i in arrow][:2]!r}: the pre-#319 shape is "
                       "back, and #319 replaced it with the `[jack]` header over a `\u2502 ` gutter")
    if not user:
        return False, ("no `operator@jack \u276f ` row in the raw grid: the typist's turn is not "
                       "drawn as a command, so this capture cannot witness #319 at all")
    if len(user) > 1:
        return False, (f"{len(user)} prompt-wordmark rows at {user!r}: one submitted turn draws one "
                       "command row, so this is a repeated or echoed prompt")
    label = [i for i, r in enumerate(raw_rows) if _SPEAKER_JACK_LABEL.match(r)]
    if not label:
        return False, ("no `[jack] <clock>` header row in the raw grid: Jack's reply carries no "
                       "speaker header, which is the ambiguity #319 exists to remove")
    gutter = [i for i, r in enumerate(raw_rows) if r.startswith(_SPEAKER_GUTTER)]
    if not gutter:
        return False, (f"no row opens with the reply gutter {_SPEAKER_GUTTER!r}: Jack's block has "
                       "no straight left edge, so the two turns cannot be told apart")
    # ORDER: the reply follows the turn it answers. A header ABOVE the user's command means the
    # grid is not one exchange, in which case the attribution proves nothing about this turn.
    if label[0] < user[0]:
        return False, (f"the `[jack]` header (row {label[0]}) sits ABOVE the user's command "
                       f"(row {user[0]}): this is not the reply to that turn")
    if gutter[0] < label[0]:
        return False, (f"a gutter row (row {gutter[0]}) sits ABOVE Jack's header (row "
                       f"{label[0]}): the bar belongs to the reply, not to an earlier block")
    # DISJOINT MARKS: neither speaker may wear the other's shape.
    if any(_SPEAKER_USER.match(r) for r in raw_rows if r.startswith(_SPEAKER_GUTTER)):
        return False, (f"a row opens with BOTH the user wordmark and the reply gutter "
                       f"{_SPEAKER_GUTTER!r}: the two speakers must not share a mark")
    if any(r.strip() == "\u276f" for r in raw_rows) and any(
            _SPEAKER_GUTTER in r for r in raw_rows if r.strip() == "\u276f"):
        return False, "the composer prompt row carries the reply gutter: the idle composer is not a reply"
    # MEASURED: the reply's own first row is on the gutter. This is the claim the operator reads,
    # so it is asserted against the served text rather than inferred from the presence of any bar.
    if reply:
        head = reply.split("\n")[0].strip()
        carrying = [i for i, r in enumerate(raw_rows) if head and head in r]
        if carrying and not any(raw_rows[i].startswith(_SPEAKER_GUTTER) for i in carrying):
            return False, (f"the reply {head!r} is drawn on row(s) {carrying!r} with NO gutter "
                           "prefix: Jack's answer is flush-left, so it reads as unattributed text")
    return True, ""


# --- #319 slice 3: the HUE half, judged from the attribute sidecar ----------------------------
# `check_speaker_identity` above grades the SHAPES. #319's done-when is that it is obvious WHICH
# TURN IS WHOSE, and the design answers that with a shape per speaker and the hue only as a SECOND
# signal (`docs/spec/tui/speaker-identity.md` §1) — so colour is graded as an independent property,
# never as a substitute for the shapes. Both rules bind to the Jack chain for the same reason: the
# reference draws its typist as `you ▸ <text>` and has no user band at all.
#
# These are not invented. They are what `crates/jack-tui/src/theme.rs` resolves for the speaker
# tokens in the DARK table (`theme.rs:315-318`), and they were CONFIRMED against a real 120x40
# recording of `jack-trial-a828/bin/jack` — a CI-built binary of main `a8287884` (2026-11-16), which
# contains both #319 colour commits (`411cf022`, `2d8338c7`). A settled submit frame carried
# `fg=7fd7ff bg=12241a` (27 cells, the operator's turn on its band), `fg=39ff88` (6 cells, Jack's
# reply) and `fg=1f8a4c` (2 cells, the gutter bar), plus a full-width `bg=12241a` wash of 93 cells.
# PROVENANCE RULE for any future edit here: capture evidence must come from a CI-built binary of
# CURRENT main or the MR's own artifact — never a `target/debug` binary, which is a stale snapshot
# of whatever tree last built it and can predate the very change being judged. `theme.rs` is
# byte-identical between `a8287884` and this branch, so these constants hold on both.
#     Token::SpeakerUser     #7FD7FF  the operator's voice
#     Token::SpeakerJack     #39FF88  Jack's one signature accent
#     Token::SpeakerJackDim  #1F8A4C  the same accent, receded for the gutter bar
#     Token::UserBand        #12241A  a faint tint, BACKGROUND only
# pyte reports lowercase hex without `#`, so these are compared as lowercase strings.
#
# #319 slice 4 — the LIGHT table. The issue says the look "must stay readable on dark *and* light
# terminals; test both", and until this slice the rule graded the dark palette only, because no
# capture recorded a light frame. These are `Theme::light()`'s values for the same four tokens
# (`theme.rs:341-344`). They are NOT a shade-rotated copy of the dark set: the light band is a
# pale tint (`eef7f1`) behind DARK ink rather than a dark tint behind bright ink, so a rule that
# assumed "the band is darker than chat" would invert. Only the RELATIONSHIPS carry over — an
# operator hue distinct from Jack's, both accents inside a reply block, the band behind the turn
# and never under Jack — which is what lets one rule grade two tables.
_SPEAKER_USER_FG = "7fd7ff"
_SPEAKER_JACK_FGS = ("39ff88", "1f8a4c")
_SPEAKER_USER_BG = "12241a"
_SPEAKER_PALETTES = {
    "dark": {"user_fg": _SPEAKER_USER_FG, "jack_fgs": _SPEAKER_JACK_FGS,
             "user_bg": _SPEAKER_USER_BG},
    "light": {"user_fg": "005f87", "jack_fgs": ("0f7a3f", "5b9a74"), "user_bg": "eef7f1"},
}
THEME_NAMES = tuple(sorted(_SPEAKER_PALETTES))


def check_speaker_colour(attr_rows, theme="dark"):
    """Judge the PALETTE of a settled frame for #319's hue half. Returns `(ok, reason)`.

    `attr_rows` is the `<step>.attrs.json` map: `{row: {col: [fg, bg]}}`, already sparse — only
    cells whose colour is not the terminal default are present (see the `attrs()` closure inside
    `_drive_once`, which is what writes this sidecar).

    `theme` selects the palette table the frame was rendered under (`THEME_NAMES`). The rule is
    the same for both by design: it grades RELATIONSHIPS — an operator hue distinct from Jack's,
    both accents inside a reply block, the band behind the turn and never under Jack — not literal
    hex, so the dark and light tables are two values of one contract rather than two rules.

    Judged as independent properties, so each failure names its own cause:
      * the operator's turn sits ON ITS BAND — a `UserBand` background exists AND their glyphs are
        drawn in `SpeakerUser` over it;
      * Jack's block wears HIS accent (`SpeakerJack` or its receded `SpeakerJackDim`), and never
        sits on the user's band, so the two turns do not share a colour;
      * the user's accent never appears on a NON-band background — that is the band being dropped
        while the text keeps its hue, which is exactly what a regression to a bare-echo composer
        would paint.

    REFUSES TO PASS VACUOUSLY. A frame with no coloured cell at all cannot witness the hue: that
    is a mono render (`Theme::mono()` resolves every token to `DEFAULT_FG`, and `tui.rs:5738`
    returns the line untouched under `is_mono()`, dropping the band by design) or a capture
    recorded before the attribute sidecar existed. Reporting that as a PASS would be the
    empty-vs-broken trap this gate refuses elsewhere, so it is reported as UNWITNESSED — a colour
    claim is simply not graded on a frame that carries no colour.

    An UNKNOWN `theme` is refused rather than defaulted: silently grading a light frame against
    the dark table would report a correct render as a defect, and the reason would name the wrong
    layer.
    """
    if theme not in _SPEAKER_PALETTES:
        return False, (f"unknown theme {theme!r}: the gate knows {list(THEME_NAMES)!r} and cannot "
                       "grade a palette it has no table for")
    pal = _SPEAKER_PALETTES[theme]
    user_fg, jack_fgs, user_bg = pal["user_fg"], pal["jack_fgs"], pal["user_bg"]
    if not attr_rows:
        return False, ("no coloured cell in this frame: it cannot witness the hue half of #319 "
                       "(a mono render resolves every token to the default foreground, and a "
                       "capture recorded before the attribute sidecar carries no palette at all)")
    band = [(y, x) for y, cells in attr_rows.items() for x, (fg, bg) in cells.items()
            if bg == user_bg]
    user_on_band = [(y, x) for y, x in band if attr_rows[y][x][0] == user_fg]
    user_off_band = [(y, x) for y, cells in attr_rows.items() for x, (fg, bg) in cells.items()
                     if fg == user_fg and bg != user_bg]
    jack = [(y, x) for y, cells in attr_rows.items() for x, (fg, bg) in cells.items()
            if fg in jack_fgs]
    jack_on_band = [(y, x) for y, x in jack if attr_rows[y][x][1] == user_bg]
    if not band:
        return False, (f"no cell carries the operator's band background {user_bg!r}: the "
                       "user's turn is not washed, so the two turns differ by hue alone")
    if not user_on_band:
        return False, (f"the band is drawn but no cell in it uses the user accent "
                       f"{user_fg!r}: the operator's glyphs are not on their own hue")
    if not jack:
        return False, (f"neither Jack accent {jack_fgs!r} appears in the frame: his block "
                       "carries no signature colour, so the hue claim is not witnessed")
    if jack_on_band:
        return False, (f"Jack's accent is drawn on the user's band at {jack_on_band[:3]!r}: the "
                       "reply is inside the operator's turn, so the two turns share a colour")
    if user_off_band:
        return False, (f"the user accent appears on a non-band background at "
                       f"{user_off_band[:3]!r}: the band was dropped while the hue survived, which "
                       "is the bare-echo composer #319 replaced")
    return True, ""


def refuse(message):
    """Stop with status 2 — the INCOMPARABLE / vacuous-comparison exit.

    The status is load-bearing, not decoration: the CI slice-diff step treats rc=1 as a valid
    outcome ("the slice changed the render") and rc=2 as the only red. A bare
    `sys.exit(message)` exits 1, so a harness defect (missing manifest or step, mismatched
    window, mismatched mock scenario) would be read as a legitimate DIFFERENT render. Print the
    reason, then exit 2.
    """
    print(message, file=sys.stderr)
    sys.exit(2)


def load_baseline(dir_path, steps):
    """The recorded reference grids: the ORACLE when no live --ref is given.

    A missing step file is exit 2, never a skip: a baseline that cannot answer for a step would
    make the gate vacuously green on exactly the step it failed to record.
    """
    snaps = []
    for label in step_labels(steps):
        fn = _step_file(dir_path, label)
        if not os.path.exists(fn):
            refuse(f"tui_parity_gate: baseline has no {fn!r} — refusing a vacuous PASS")
        with open(fn) as f:
            snaps.append((label, f.read().rstrip("\n")))
    return snaps


def record_baseline(dir_path, steps, snaps, oracle, exited,
                    cols=DEFAULT_COLS, rows=DEFAULT_ROWS, capture_label=None,
                    mock_tool=None, mock_reply=None, mock_thinking=None, mock_fault=None,
                    attr_snaps=None, theme=None):
    """Write the oracle's grids (raw sidecar + NORMALISED step) plus a manifest.

    The same writer serves the 120x40 parity baseline and the #295 capture: a capture is just a
    recording at a caller-chosen window with no comparison — one harness, not two.
    `capture_label` is checked-in provenance (the build/job a committed capture came from); it is
    omitted when not given, so the parity baseline's manifest stays byte-unchanged.

    Each step gets TWO files: `<step>.txt`, the normalised grid the comparison reads (unchanged
    bytes), and `<step>.raw.txt`, the pyte display verbatim — no mask, no per-line rstrip, no
    wrap; blank rows between content stay empty lines. The sidecar is written in the CAPTURE path
    only; `--diff` neither writes nor requires it. `raw_steps` is recorded only here, where the
    files are actually written, so the manifest can never claim a sidecar that is not on disk.
    """
    os.makedirs(dir_path, exist_ok=True)
    # Attributes are keyed by label, and only a CAPTURE passes them (`--record`): the parity
    # baseline's writer call sites pass none, so its manifest and its files stay byte-unchanged.
    attr_by_label = dict(attr_snaps or ())
    for label, grid in snaps:
        norm = "\n".join(normalise(grid)) + "\n"
        # `grid` is the rendered TEXT ("\n".join(screen.display)), one line per row — joining it
        # again would join characters. No terminator, so the file is the joined rows exactly.
        raw = grid.rstrip("\n")
        with open(_step_file(dir_path, label), "w") as f:
            f.write(norm)
        with open(_raw_step_file(dir_path, label), "w") as f:
            f.write(raw)
        if label in attr_by_label:
            with open(_attr_step_file(dir_path, label), "w") as f:
                json.dump(attr_by_label[label], f, indent=1, sort_keys=True)
                f.write("\n")
        # Visible per step, so a missing sidecar is a line in the trace rather than an absent file
        # someone has to go looking for. Both operands are `str`, so both counts are CHARACTERS,
        # not bytes — the files are written text-mode and a U6 grid carries `●`/`⎿` at 3 bytes
        # each. `norm` keeps its terminator on disk; the print drops it so the two numbers are
        # the same kind of quantity (at 160x40 a healthy capture is 6439 by geometry).
        norm_chars = len(norm.rstrip("\n"))
        print(
            f"[tui_parity_gate] step {label!r}: raw {len(raw)} chars, "
            f"normalised {norm_chars} chars"
        )
    manifest = {
        # True because the sidecars above were just written; a capture without files must never
        # carry this flag (a provenance lie the reader would trust).
        "raw_steps": True,
        "window": [cols, rows],
        "script": step_labels(steps),
        "oracle": oracle,
        "oracle_exited_on_ctrl_c": exited,
        "format": "normalised pyte grid (tui_parity_gate.normalise), one line per row",
    }
    if capture_label:
        manifest["capture_label"] = capture_label
    if mock_tool:
        # A capture that rendered a TOOL ROW must never be diffed against one that had no tool
        # turn: the manifest carries the scenario so the comparison can refuse, not mislead.
        manifest["mock_tool"] = mock_tool
    if mock_reply:
        # Same contract one axis over (#295/U8): a capture whose reply was long enough to FOLD must
        # never be diffed against one whose reply could not. `0`/absent means the default text turn,
        # so every capture recorded before this key existed keeps its meaning.
        manifest["mock_reply"] = mock_reply
    if mock_thinking:
        # And again for the REASONING axis (#295/U1): a capture whose turn streamed thinking must
        # never be diffed against one that streamed none, because the reasoning block is the whole
        # subject of the comparison. Absent means the text-only turn, so every earlier capture keeps
        # its meaning.
        manifest["mock_thinking"] = mock_thinking
    if mock_fault:
        # And again for the FAULT axis (#295/U3): a capture of a REFUSED turn must never be diffed
        # against one that got an answer, because "the turn failed and said why" versus "the turn
        # succeeded" is the entire subject. Absent means the successful turn, so every earlier
        # capture keeps its meaning — and this is the only axis whose absence is the SUCCESS path.
        manifest["mock_fault"] = mock_fault
    if theme:
        # #319 slice 4 — the PALETTE axis. The attribute sidecar records what was painted; this
        # records WHICH TABLE was meant to paint it, so a colour rule is run against the palette it
        # was actually given rather than the one it assumed. Absent means the dark table (the
        # operator's default, `theme.rs:220`), so every capture recorded before this key existed
        # keeps its meaning — the same "absence is the default, not a missing value" contract the
        # mock axes use.
        manifest["theme"] = theme
    with open(os.path.join(dir_path, "manifest.json"), "w") as f:
        json.dump(manifest, f, indent=2)
        f.write("\n")


# --- capture comparison (#295) ----------------------------------------------------------------
def load_capture(dir_path):
    """Read one recorded capture: its manifest plus each step's normalised rows.

    A capture is the `--record` output. Its manifest names the script and the window, so the
    comparison never needs a --script flag and cannot silently compare two different windows.

    Steps are read BY NAME from the manifest, never by walking the directory, so the `<step>.raw.txt`
    sidecars a capture also writes are invisible here — `--diff` ignores them in both directions.

    Each stored row is re-run through the SPEAKER-NICK mask (`_TRANSCRIPT_NICK`) on the way in.
    The files are already NORMALISED at write time, so the full `normalise()` would double-apply
    (and re-mask a `<REPLY>`); the nick sub is idempotent, so re-applying it is exact. It has to
    happen HERE because every entry committed before the mask existed stores the literal recording
    login (`<operator>`) while a fresh record writes the mask (`<n>`) — without this, one host would
    red the slice diff against every older entry for a reason that is not the render.
    """
    manifest_path = os.path.join(dir_path, "manifest.json")
    if not os.path.exists(manifest_path):
        refuse(f"tui_parity_gate: {dir_path!r} has no manifest.json — not a capture directory")
    with open(manifest_path) as f:
        manifest = json.load(f)
    labels = manifest.get("script")
    if not labels:
        refuse(f"tui_parity_gate: {manifest_path!r} names no script — refusing a vacuous diff")
    snaps = []
    for label in labels:
        fn = _step_file(dir_path, label)
        if not os.path.exists(fn):
            refuse(f"tui_parity_gate: capture has no {fn!r} — refusing a vacuous diff")
        with open(fn) as f:
            text = f.read()
        # An empty file is an EMPTY GRID (normalise() drops blank rows), not one blank row.
        rows = text.rstrip("\n").split("\n") if text.strip("\n") else []
        rows = [_TRANSCRIPT_NICK.sub(lambda m: m.group(1) + "<n>", r) for r in rows]
        snaps.append((label, rows))
    return manifest, snaps


def compare_captures(before_dir, after_dir):
    """Per-step before/after rows. Returns (window, [(label, before_rows, differing_rows)]).

    `differing_rows` is a list of (row_index, before, after) with `<missing>` for a row absent on
    one side, so a capture that LOST or GAINED rows reports every shifted row rather than only
    the first mismatch. A window or script mismatch is exit 2: comparing across windows or
    scripts is meaningless, never a PASS.
    """
    bm, before = load_capture(before_dir)
    am, after = load_capture(after_dir)
    if bm.get("window") != am.get("window"):
        refuse(f"tui_parity_gate: window mismatch {bm.get('window')} vs {am.get('window')} — "
               f"a before/after pair must be captured at the SAME window")
    if [l for l, _ in before] != [l for l, _ in after]:
        refuse(f"tui_parity_gate: script mismatch {[l for l, _ in before]} vs "
               f"{[l for l, _ in after]} — a before/after pair must run the SAME script")
    # The script LABEL cannot see the mock scenario: the same script run with and without
    # `--mock-tool` would compare a tool-row capture against one that never made a tool call.
    # Missing key = the original text-only turn, so existing captures keep their meaning.
    if bm.get("mock_tool") != am.get("mock_tool"):
        refuse(f"tui_parity_gate: mock-tool mismatch {bm.get('mock_tool')!r} vs "
               f"{am.get('mock_tool')!r} — a before/after pair must run the SAME mock scenario")
    # The reply LENGTH is the second scenario axis (#295/U8). The script label and the tool key are
    # both blind to it: the same script and the same `--mock-tool` with and without `--mock-reply
    # long` differ only in how wide the answer is, and a folded grid compared against an
    # eight-character one is a before/after pair whose whole delta is the scenario.
    if bm.get("mock_reply") != am.get("mock_reply"):
        refuse(f"tui_parity_gate: mock-reply mismatch {bm.get('mock_reply')!r} vs "
               f"{am.get('mock_reply')!r}: a before/after pair must run the SAME mock scenario")
    # And the REASONING axis (#295/U1): with and without `--mock-thinking` the same script renders
    # one grid carrying a reasoning block and one that never received a `thinking_delta` at all, so a
    # pair spanning the two would report the scenario as if it were the renderer's behaviour.
    if bm.get("mock_thinking") != am.get("mock_thinking"):
        refuse(f"tui_parity_gate: mock-thinking mismatch {bm.get('mock_thinking')!r} vs "
               f"{am.get('mock_thinking')!r}: a before/after pair must run the SAME mock scenario")
    # And the FAULT axis (#295/U3): with and without `--mock-fault` the same script renders one grid
    # whose turn was REFUSED and one whose turn got an answer, so a pair spanning the two would
    # report the failure sentence as if it were the renderer's behaviour.
    if bm.get("mock_fault") != am.get("mock_fault"):
        refuse(f"tui_parity_gate: mock-fault mismatch {bm.get('mock_fault')!r} vs "
               f"{am.get('mock_fault')!r}: a before/after pair must run the SAME mock scenario")
    # And the PALETTE axis (#319 slice 4): the same script, the same window and the same mock
    # scenario render one grid under the dark table and one under the light, so a pair spanning the
    # two would report every coloured cell as a layout difference. Absent means dark (the
    # `theme.rs:220` default and the contract `record_baseline` documents), so the comparison
    # NORMALISES a missing key to "dark" on both sides rather than comparing raw values: an
    # unthemed capture recorded before this axis existed must still pair with an explicitly-dark
    # one, and comparing `.get("theme")` directly would refuse that legitimate pair.
    if (bm.get("theme") or "dark") != (am.get("theme") or "dark"):
        refuse(f"tui_parity_gate: theme mismatch {bm.get('theme')!r} vs "
               f"{am.get('theme')!r}: a before/after pair must be captured under the SAME theme")
    results = []
    for (label, br), (_, ar) in zip(before, after):
        diff = []
        for i in range(max(len(br), len(ar))):
            b = br[i] if i < len(br) else "<missing>"
            a = ar[i] if i < len(ar) else "<missing>"
            if b != a:
                diff.append((i, b, a))
        results.append((label, br, diff))
    return bm.get("window"), results


def run_capture_diff(before_dir, after_dir):
    """Print the per-step summary: which steps differ, and which rows of each."""
    window, results = compare_captures(before_dir, after_dir)
    w = f"{window[0]}x{window[1]}" if isinstance(window, list) and len(window) == 2 else window
    print(f"[295] capture diff: {before_dir} -> {after_dir} (window {w})")
    differs = []
    for label, br, diff in results:
        if not diff:
            print(f"  step {label!r}: MATCH ({len(br)} row(s))")
            continue
        differs.append(label)
        rows = [i for i, _, _ in diff]
        print(f"  step {label!r}: DIFF in {len(diff)} row(s), indices {rows}")
        for i, b, a in diff:
            print(f"    row {i} before: {b!r}")
            print(f"    row {i} after:  {a!r}")
    # Verdict words name the FACT, not a judgement: in the reproducibility check IDENTICAL is what
    # passes; for a #295 look-and-feel slice DIFFERENT is the deliverable, and the rows below say
    # exactly what moved. Exit 2 alone (incomparable captures) is always a hard error.
    if differs:
        print(f"CAPTURE DIFF: DIFFERENT — {len(differs)} of {len(results)} step(s) differ: "
              f"{differs}")
        return 1
    print(f"CAPTURE DIFF: IDENTICAL — all {len(results)} step(s) match at {w}.")
    return 0


# --- diff -------------------------------------------------------------------------------------
# The two implementations render the SUBMITTED user message in different conventions, and both
# are correct for their own UI: the reference re-draws it as a `❯ <text>` row in its transcript,
# Jack scrolls it as `you ▸ <text>` and, from #319, as a typed-command row
# `operator@jack ❯ <text>` (`crates/jack-tui/src/tui.rs:48`, pushed at `:2267`). A projection that
# only knows `❯ ` reads Jack's rendered turn as an empty screen (measured:
# `prompt_in_transcript=False` on a grid that visibly contains `you ▸ hello world`). Accept ALL
# THREE shapes, and ONLY a user-row shape — so a reply that happens to quote the prompt
# (`jack ▸ …`, `│ …`) cannot satisfy it.
#
# The #319 arm is a WIDENING, not a replacement: the old `you ▸ ` and the reference `❯ ` shapes
# stay live so this gate is green on the tree BEFORE #319 and after it. The toxic shape (#795's
# default) is a WIDENING too, on the same rule: `[hh:mm] <nick> text`, the classic client's
# transcript line. It cannot be confused with the composer — `[zoe] > ` closes its bracket with a
# `>` where the transcript row puts the speaker — so quoting the prompt still cannot satisfy it.
_USER_ROW = re.compile(
    r"^[ \t]*(?:\u276f\s|operator@jack\s*\u276f\s|.*\byou\s*\u25b8|\[\d{1,2}:\d{2}\]\s<)"
)
# The composer row: a BARE chevron, with the live buffer after it (#132). The `#319` typed-command
# transcript row (`operator@jack ❯ …`) deliberately does NOT qualify — if the composer row were
# itself unrecognisable, treating a transcript row as the composer would compare the typed text
# against the wrong row.
#
# The toxic prompt `[zoe] > ` is the same bare-row shape behind a nick banner, so it joins on the
# identical terms: the nick bracket is consumed, then the `>` must stand BARE (end of row or a
# space and the buffer). The toxic TRANSCRIPT row `[hh:mm] <nick> …` has `<` after the bracket, so
# it still does not qualify and the two cannot be swapped.
_COMPOSER = re.compile(r"^[ \t]*(?:\u276f(?:\s|$)|\[[^\]\s]*\]\s?>(?:\s|$))")
# The same row under the toxic default, rewritten to the reference's bare `❯` so a default-theme
# frame stays grid-comparable to the reference baselines (#795). Anchored, so only a row that IS
# the composer is touched, and the `>` must stand bare exactly as `_COMPOSER` requires.
_COMPOSER_TOXIC = re.compile(r"^([ \t]*)\[[^\]\s]*\]\s?>(?=\s|$)")


def _is_user_row(line, typed):
    s = line.strip()
    return bool(typed) and typed in s and bool(_USER_ROW.match(s))


def project_post_turn(lines, typed):
    """The stable structure of a frame AFTER a submitted turn.

    A submitted turn streams LIVE MODEL OUTPUT (and, on the reference, arbitrary tool calls whose
    count and wrapping vary run to run) — that is not UI and cannot be grid-compared: measured,
    the same reference produced a 1-line reply in one run and three reply lines + a tool row +
    a spinner in the next. What IS UI and must match is structural: the typed prompt appears in
    the transcript, and the composer is cleared. Compare that projection, cell-exact elsewhere.
    """
    composer = None
    for i, ln in enumerate(lines):
        if _COMPOSER.match(ln):
            composer = i
    if composer is None:
        # FAIL CLOSED. The previous code read `composer_line = ""` and therefore reported
        # `composer_cleared=True` for a frame in which NO composer row was found — a vacuous pass
        # that would call a deleted composer row "cleared". We cannot witness a clear we cannot
        # locate, so report the negative; the self-test's absent-composer arm watches it fire.
        return [
            f"prompt_in_transcript={any(_is_user_row(ln, typed) for ln in lines)}",
            "composer_cleared=False",
        ]
    composer_line = lines[composer]
    before = lines[:composer]
    return [
        f"prompt_in_transcript={any(_is_user_row(ln, typed) for ln in before)}",
        f"composer_cleared={typed not in composer_line}",
    ]


# Rows that stand for a DECLARED non-comparison region (see the module docstring). Their CONTENT is
# already masked to one marker; their PRESENCE must be dropped too, because it is not a property of
# the implementation: measured, the SAME reference binary renders the welcome box on its first run
# per `HOME` and not on later runs, so comparing the marker compares the caller's home directory.
# Dropping the marker keeps the rows below it aligned, which is what the grid comparison is about.
#
# `<ART>` is dropped for the same reason, and the row arithmetic is deliberately ASYMMETRIC: the
# Jack side collapses six raw wordmark rows (or one, at or below 60 columns) to one marker, the
# reference collapses its framed welcome box (many rows) to one `<BANNER>`. Both markers are then
# dropped, so the divergence this declares is the BANNER REGION as a whole — `paint`/`type` no
# longer compare it. `diff_steps` prints the consumed rows and the raw/normalised counts per step
# so that asymmetry is visible in the trace rather than silently balanced.
_DECLARED_MARKS = ("<BANNER>", "<ART>")


def _drop_declared(lines: list[str]) -> list[str]:
    return [ln for ln in lines if ln not in _DECLARED_MARKS]


def _art_rows(text: str) -> list[str]:
    """The raw rows the `<ART>` mask consumes, so the trace can name them.

    Mirrors the mask's own predicate and order: blank rows are dropped BEFORE the art test (a blank
    closes the block), then a COMPACT mark or an art start row is consumed. Ramp-only rows continue
    an art block already open, and a row carrying ink from the ramp next to box-drawing ends it.
    """
    out: list[str] = []
    in_art = False
    for ln in text.split("\n"):
        line = ln.rstrip()
        if not line.strip():
            in_art = False
            continue
        if _ART_COMPACT.match(line) or _ART_START.match(line):
            out.append(ln)
            in_art = True
            continue
        if in_art and _ART_ROW.match(line):
            out.append(ln)
            continue
        in_art = False
    return out


def _trace_rows(label: str, text: str, norm: list[str]) -> None:
    """Per-step row arithmetic, printed on the real compare path.

    A mask that folds rows is a coverage change, so it must be READABLE in the trace: name every
    row `<ART>` consumed and give the raw -> normalised -> compared counts for each side. The
    counts are deliberately ASYMMETRIC between the sides (six Jack wordmark rows against the
    reference's framed welcome box) and are printed rather than silently balanced.
    """
    art = _art_rows(text)
    print(f"[{label}] rows: raw {len(text.split(chr(10)))} -> normalised {len(norm)} -> "
          f"compared {len(_drop_declared(norm))}; <ART> masked {len(art)} row(s)")
    for r in art:
        print(f"[{label}]   <ART> consumed {r.rstrip()[:36]!r}…")


def diff_steps(ref_snaps, jack_snaps, ref_exited, jack_exited, trace=False):
    """Return a list of human-readable divergences (empty == parity)."""
    problems = []
    if len(ref_snaps) != len(jack_snaps):
        problems.append(f"step count differs: ref {len(ref_snaps)} vs jack {len(jack_snaps)}")
        return problems
    typed = ""
    post_turn = False
    for (rlabel, rgrid), (jlabel, jgrid) in zip(ref_snaps, jack_snaps):
        r_norm, j_norm = normalise(rgrid), normalise(jgrid)
        rn, jn = _drop_declared(r_norm), _drop_declared(j_norm)
        if trace:
            _trace_rows(f"{rlabel}/reference", rgrid, r_norm)
            _trace_rows(f"{rlabel}/jack", jgrid, j_norm)
        if not rn and not jn:
            continue
        if not rn or not jn:
            side = "reference" if not rn else "jack"
            problems.append(f"[{rlabel}] {side} rendered NOTHING (empty grid) — divergence, not a skip")
            continue
        if rlabel.startswith("type "):
            typed = rlabel[5:]
        if rlabel.startswith("submit"):
            post_turn = True
        if post_turn:
            rp, jp = project_post_turn(rn, typed), project_post_turn(jn, typed)
            if rp != jp:
                problems.append(f"[{rlabel}] post-turn structure differs: "
                                f"ref={rp} jack={jp}")
            continue
        if rn != jn:
            for i in range(max(len(rn), len(jn))):
                rl = rn[i] if i < len(rn) else "<missing>"
                jl = jn[i] if i < len(jn) else "<missing>"
                if rl != jl:
                    problems.append(f"[{rlabel}] line {i}: ref={rl!r} jack={jl!r}")
                    break
    # A recorded baseline carries no exit state; only a live oracle can compare it.
    if ref_exited is not None and jack_exited is not None and ref_exited != jack_exited:
        problems.append(f"Ctrl-C exit: reference exited={ref_exited}, jack exited={jack_exited}")
    return problems


# --- self-test --------------------------------------------------------------------------------
def self_test():
    fails = 0

    def ok(m):
        print(f"  ok:   {m}")

    def bad(m):
        nonlocal fails
        print(f"  FAIL: {m}", file=sys.stderr)
        fails += 1

    # Normalisation collapses the legitimate noise...
    a = "❯ hello world   \nv1.2.3-local+gabc1234\n  handle 7f3a9c22-1111-2222-3333-444455556666"
    b = "❯ hello world\nv9.9.9\n  handle 00000000-0000-0000-0000-000000000000"
    if normalise(a) == normalise(b):
        ok("normalise masks trailing pad, version and session id")
    else:
        bad(f"normalise should have collapsed legit noise: {normalise(a)} != {normalise(b)}")

    # The working spinner's verb is random per run; masking it must not hide a side with NO spinner.
    if normalise("✻ Cogitating…") == normalise("✻ Pondering…"):
        ok("normalise masks the random spinner verb")
    else:
        bad("normalise should collapse 'Cogitating…' and 'Pondering…'")
    if normalise("✻ Cogitating…") != normalise(""):
        ok("a missing spinner row still diverges (masking is not 'always equal')")
    else:
        bad("an absent spinner row must remain a divergence")

    # #319 stage 2's status row must collapse to the SAME marker, so the two trees compare; and it
    # must NOT reach into reply rows that merely share the `jack ▸ ` lead.
    if normalise("jack ▸ .oOo. Thinking…") == normalise("✻ Cogitating…"):
        ok("#319 status row masks to the SAME <SPINNER> marker as the reference's")
    else:
        bad("the #319 status row must collapse to <SPINNER>")
    jr = "\n".join(normalise("jack ▸ hello world"))
    if "<SPINNER>" not in jr and "hello world" in jr:
        ok("a jack reply row stays content, not <SPINNER> (the mask is glyph-specific)")
    else:
        bad(f"a jack reply row was wrongly masked or lost: {jr}")
    if normalise("jack ▸ .oOo. Thinking…") != normalise(""):
        ok("a missing #319 status row still diverges (masking is not 'always equal')")
    else:
        bad("an absent #319 status row must remain a divergence")

    # #295/U2: past the 30 s reveal the live row grows a clock and token pair, so an
    # END-ANCHORED predicate let those numbers reach the compared grid. Each revealed form must
    # mask to the SAME marker as the young one, or two captures of one binary disagree on numbers
    # that are not the renderer's behaviour.
    young = normalise("jack ▸ .oOo. Thinking…")
    for label, revealed in [
        ("clock only", "jack ▸ .oOo. Thinking… 2m03s"),
        ("clock + tokens", "jack ▸ .oOo. Thinking… 2m03s · ↓ 12.1k tokens"),
        ("full pair", "jack ▸ .oOo. Thinking… 12.4s · ↑ 1.2k / ↓ 12.1k tokens"),
        ("ctx + sub-agent", "jack ▸ .oOo. Thinking… 5m00s · ctx 42% · waiting on scout · 3 tools"),
    ]:
        if normalise(revealed) == young:
            ok(f"the revealed live row ({label}) masks to <SPINNER> like the young one (#295/U2)")
        else:
            bad(f"the revealed live row ({label}) leaked past the mask: {normalise(revealed)!r}")
    # And the widened predicate must still refuse CONTENT that shares the `jack ▸ ` lead — the
    # widening is a suffix allowance, not a blanket `jack ▸ ` swallow.
    for label, content in [
        ("a reply row", "jack ▸ hello world"),
        ("a gutter row", "jack ▸ │ PARITYOK"),
        ("a reply ending in an ellipsis", "jack ▸ the fold is not done…"),
    ]:
        normalized = normalise(content)
        if "<SPINNER>" not in "\n".join(normalized):
            ok(f"{label} stays content, not <SPINNER> (#295/U2 widened mask)")
        else:
            bad(f"{label} was wrongly swallowed by the widened mask: {normalized!r}")

    # ...but NOT screen content.
    c = normalise("❯ hello world\n> bye")
    d = normalise("❯ hello world\n> BYE")
    if c != d:
        ok("normalise keeps screen content (a changed word still differs)")
    else:
        bad("normalise wrongly collapsed a content change")

    # A pty read may split a multi-byte rune; the driver must HOLD the fragment, not replace it.
    # Negative control first: per-read decoding really does tear that rune, so a regression test
    # built on the split would otherwise prove nothing.
    rule = "\u2500"
    torn = b"\xe2\x94".decode("utf-8", "replace") + b"\x80".decode("utf-8", "replace")
    if torn != rule:
        ok("a mid-rune read boundary tears under a per-read decode (the control is real)")
    else:
        bad("the split-rune control did not tear — a regression test on it would be vacuous")
    dec = _utf8_stream_decoder()
    held = dec.decode(b"\xe2\x94") + dec.decode(b"\x80") + dec.decode(b"", final=True)
    if held == rule:
        ok("an incremental decoder holds a rune split across reads (#442 u6 torn rule)")
    else:
        bad(f"a split rune was replaced instead of held: {held!r}")

    # The diff FAILS on a perturbed grid and passes on an equal one.
    base = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯ hello world")]
    same = [("paint", "❯   \n? for shortcuts"), ("type hello world", "❯ hello world   ")]
    if diff_steps(base, same, True, True) == []:
        ok("diff PASSES on grids that differ only by legitimate noise")
    else:
        bad(f"diff should PASS on noise-only difference: {diff_steps(base, same, True, True)}")
    broke = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯")]
    if diff_steps(base, broke, True, True):
        ok("diff FAILS when a step's content diverges")
    else:
        bad("diff should FAIL on a diverged step")

    # After a submit, the LIVE turn text is not comparable; the stable structure is: the prompt is
    # in the transcript and the composer is cleared.
    head = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯ hello world")]
    ref_t = head + [("submit", "❯ hello world\n● live reply A\n────\n❯\n────\n  ? for shortcuts")]
    jac_t = head + [("submit", "you ▸ hello world\njack ▸ reply B\n────\n❯\n────\n hint")]
    if diff_steps(ref_t, jac_t, True, True) == []:
        ok("post-turn steps compare structure, not the live model's text")
    else:
        bad(f"post-turn projection should ignore reply text: {diff_steps(ref_t, jac_t, True, True)}")
    jac_noprompt = head + [("submit", "jack ▸ reply\n────\n❯\n────\n hint")]
    if diff_steps(ref_t, jac_noprompt, True, True):
        ok("a post-turn frame with no prompt in the transcript still diverges")
    else:
        bad("a missing prompt echo after submit must diverge")
    jac_uncleared = head + [("submit", "you ▸ hello world\n────\n❯ hello world\n────\n hint")]
    if diff_steps(ref_t, jac_uncleared, True, True):
        ok("a composer that is not cleared after submit still diverges")
    else:
        bad("an uncleared composer after submit must diverge")

    # --- #319 transition window: the transcript row is `operator@jack ❯ <text>`, the composer row
    # is still a BARE `❯ ` (tui.rs:1348). The widened projection must pass the NEW shape, and both
    # FAIL PATHS must be watched firing on the new shape — a widening nobody has seen red is not
    # evidence, and a locator that answers when it found nothing is the false-green generator.
    jack319 = head + [("submit",
                       "operator@jack ❯ hello world\n│ reply B\n────\n❯\n────\n hint")]
    if diff_steps(ref_t, jack319, True, True) == []:
        ok("#319 typed-command prompt row satisfies the projection (widened shape)")
    else:
        bad(f"the #319 prompt row must satisfy the projection: "
            f"{diff_steps(ref_t, jack319, True, True)}")
    jac319_noprompt = head + [("submit", "│ reply B\n────\n❯\n────\n hint")]
    if diff_steps(ref_t, jac319_noprompt, True, True):
        ok("#319 frame with the prompt row DELETED still diverges (fail path watched)")
    else:
        bad("a deleted #319 prompt row must diverge")
    jac319_uncleared = head + [("submit",
                                "operator@jack ❯ hello world\n│ reply B\n────\n"
                                "❯ hello world\n────\n hint")]
    if diff_steps(ref_t, jac319_uncleared, True, True):
        ok("#319 uncleared composer still diverges (control re-based on the new shape)")
    else:
        bad("an uncleared composer under the #319 shape must diverge")
    no_composer_grid = "operator@jack ❯ hello world\n│ reply B\n────\n hint"
    project = project_post_turn(normalise(no_composer_grid), "hello world")
    if ("composer_cleared=False" in project
            and diff_steps(ref_t, head + [("submit", no_composer_grid)], True, True)):
        ok("an ABSENT composer row fails CLOSED (no vacuous composer_cleared=True)")
    else:
        bad(f"a missing composer row must fail closed: {project}")

    # --- the #319 launch WORDMARK. It is brand art in a declared non-comparison region: mask it
    # to ONE marker, drop that marker, and prove the mask is LEAD-ANCHORED on the wordmark's own
    # glyphs so it can never eat the composer rule (`─`), the hints row, or a reply that quotes
    # block glyphs. Row arithmetic is asymmetric by design and is printed by `diff_steps --trace`.
    # #493: the mark is six rows; its bottom row leads with the closing shadow `╚═══╝`, which is
    # why `═` U+2550 (and ONLY that rule glyph) is in the class. If that row stopped matching it
    # would leak into the compared grid and tui-parity would red for a brand-art row.
    art6 = ("    ██╗ █████╗  ██████╗██╗  ██╗\n"
            "    ██║██╔══██╗██╔════╝██║ ██╔╝\n"
            "    ██║███████║██║     █████╔╝ \n"
            "██  ██║██╔══██║██║     ██╔═██╗ \n"
            "╚████╔╝██║  ██║╚██████╗██║  ██╗\n"
            " ╚═══╝ ╚═╝  ╚═╝ ╚═════╝╚═╝  ╚═╝\n"
            "jack · m · /x · main\n❯")
    art1 = " ░ JACK ░\njack · m · /x · main\n❯"
    if (_drop_declared(normalise(art6)) == _drop_declared(normalise(art1)) == ["❯"]
            and len(_art_rows(art6)) == 6 and len(_art_rows(art1)) == 1):
        ok("the #319 wordmark collapses to one dropped <ART> (6-row and 1-row forms agree)")
    else:
        bad(f"wordmark mask: {_drop_declared(normalise(art6))} / "
            f"{_drop_declared(normalise(art1))}")
    rule_frame = "────────\n  ? for shortcuts\n❯"
    if _drop_declared(normalise(rule_frame)) == ["────────", "<HINTS>", "❯"]:
        ok("<ART> does not swallow the composer rule or the hints row")
    else:
        bad(f"<ART> ate a comparable row: {_drop_declared(normalise(rule_frame))}")
    reply_art = "│ ██ not a wordmark"
    if _drop_declared(normalise(reply_art)) == ["│ ██ not a wordmark"]:
        ok("<ART> is lead-anchored (a reply quoting block glyphs survives)")
    else:
        bad(f"<ART> swallowed reply content: {_drop_declared(normalise(reply_art))}")
    # #795: `toxic` is the DEFAULT theme and spells every one of these rows differently. Each arm
    # below is the same assertion as the dark one above it, on the shape that actually ships.
    toxic_frame = ("                     °      o           -!- Jack 0.2.0\n"
                   "  ▄  ▀   ▀▀███▀ ▄ ▄▀ ▀▀ ▀ \n"
                   "   ▀ ▀ ▀                  ▀     ▀\n"
                   "                    -!- cwd /work/demo\n"
                   "────────\n[zoe] > \n────────\n? for shortcuts")
    if _drop_declared(normalise(toxic_frame)) == ["────────", "❯", "────────", "<HINTS>"]:
        ok("#795: the toxic art, its -!- info column and its nick banner all mask to one <ART>")
    else:
        bad(f"toxic splash mask: {_drop_declared(normalise(toxic_frame))}")
    # #809: the shipped art is the 4-row braille wordmark, whose ink is braille ONLY. Each arm is
    # the same assertion as the #319/#795 ones above, on the shape that now ships: the whole mark
    # masks to ONE dropped <ART>, and the composer rule, the info column and the composer survive.
    braille_frame = (" ⠰⠆         ⣶          -!- Jack 0.2.0\n"
                     " ⢸⡇⢈⣉⣙⣦⣀⣾⠉⠉ ⣿⣴⣋        -!- session (unnamed)\n"
                     " ⢸⡇⣻⣥⣴⣏⠈⣷⣤⣤ ⣿⡙⣦⡀       -!- cwd /work/demo\n"
                     " ⠠⡞⠁                    -!- type /help for commands\n"
                     "────────\n❯")
    if _drop_declared(normalise(braille_frame)) == ["────────", "❯"]:
        ok("#809: the braille wordmark and its -!- info rows mask to one dropped <ART>")
    else:
        bad(f"braille splash mask: {_drop_declared(normalise(braille_frame))}")
    # A braille row behind the gutter is REPLY content, not the splash mark.
    if _drop_declared(normalise("│ ⠰⠆ not a wordmark")) == ["│ ⠰⠆ not a wordmark"]:
        ok("#809: a reply quoting braille survives the widened <ART> class")
    else:
        bad(f"braille mask ate reply content: {_drop_declared(normalise('│ ⠰⠆ x'))}")
    # #870: a startup vitals notice (and its WRAPPED tail) is declared, but the structural row
    # that ends it must survive — the whole point of ending the run rather than eating one row.
    _vt_rule = "\u2500" * 120
    _vt = "\n".join(["[note] vitals: sage.node: JACK_SAGE_BIN or run install.sh (expected at",
                      "sage-gui). Recall will fail loudly", _vt_rule, "\u276f"])
    if _drop_declared(normalise(_vt)) == [_vt_rule, "\u276f"]:
        ok("#870: a wrapped vitals notice is masked and the rule below it still compares")
    else:
        bad(f"vitals mask ate the frame below it: {_drop_declared(normalise(_vt))}")
    # ...and it must be the `vitals:` HEAD, not any `[note]`: an ordinary notice stays content.
    if normalise("[note] a child started") == ["[note] a child started"]:
        ok("#870: an ordinary notice is not swallowed by the vitals mask")
    else:
        bad(f"vitals mask ate an ordinary notice: {normalise('[note] a child started')}")
    # The `irc` theme draws a notice as `-!- text`, which `_BANNER_JACK` ALSO matches — so this is
    # the form that actually failed in CI (job 353585: line 0 was the notice's wrapped tail). The
    # identity rows above it must still collapse to one `<BANNER>`, and the tail must go with it.
    _vt_irc = "\n".join(["\u2800\u28c6 \u28c6 -!- Jack 0.2.0", "-!- vitals: sage.node: JACK_SAGE_BIN",
                          "or run install.sh", _vt_rule, "\u276f"])
    # The identity row is braille art, so it normalises to `<ART>` (not `<BANNER>`) and
    # `_drop_declared` would remove it too — assert the FULL form so the row is still witnessed.
    if normalise(_vt_irc) == ["<ART>", _vt_rule, "\u276f"]:
        ok("#870: an `-!-` vitals notice and its tail are masked, and the banner still collapses")
    else:
        bad(f"`-!-` vitals run escaped the mask: {normalise(_vt_irc)}")
    # The nick is LIVE, so it is consumed whole rather than matched by a literal `zoe`.
    if normalise("[someone-else] > hi") == ["❯ hi"]:
        ok("#795: any nick canonicalises to the reference's bare composer glyph")
    else:
        bad(f"nick canonicalisation: {normalise('[someone-else] > hi')}")
    # ...and the toxic TRANSCRIPT row must NOT be taken for the composer (it closes with `<`).
    # Its SPEAKER, though, is host identity: masked to `<n>` so a baseline recorded as `operator`
    # still matches a runner whose `USER` is `sniffski` (same row, same columns, same text).
    if normalise("[09:41] <zoe> hello world") == ["[09:41] <n> hello world"]:
        ok("#795: the toxic transcript row is content, and its live nick is masked as <n>")
    else:
        bad(f"transcript row canonicalised: {normalise('[09:41] <zoe> hello world')}")
    # The mask is HOST-INDEPENDENT: two logins that differ must not diverge (the defect this fixes).
    if normalise("[09:41] <operator> hello world") == normalise("[09:41] <sniffski> hello world"):
        ok("#795: the transcript nick is host identity — two logins normalise equal")
    else:
        bad(f"host nick leaked: {normalise('[09:41] <operator> hello world')} != "
            f"{normalise('[09:41] <sniffski> hello world')}")
    # ...but Jack's OWN nick is a product CONSTANT, so it stays literal and the two speakers stay
    # distinguishable: a reply swapped onto the operator's masked shape must still diverge.
    if normalise("[09:41] <jack> PARITYOK") == ["[09:41] <jack> PARITYOK"]:
        ok("#795: Jack's own <jack> nick survives the mask (speakers stay distinguishable)")
    else:
        bad(f"Jack's nick masked away: {normalise('[09:41] <jack> PARITYOK')}")
    if normalise("[09:41] <operator> hi") != normalise("[09:41] <jack> hi"):
        ok("#795: an operator row never normalises equal to a Jack row")
    else:
        bad("operator and Jack rows normalised equal — the speakers collapsed")
    # Both post-turn legs depend on the two matchers agreeing on that split.
    toxic_after = ("────────\n[09:41] <zoe> hello world\n────────\n[zoe] > \n────────")
    if project_post_turn(normalise(toxic_after), "hello world") == [
            "prompt_in_transcript=True", "composer_cleared=True"]:
        ok("#795: the toxic post-turn projection sees the prompt and the cleared composer")
    else:
        bad(f"toxic post-turn: {project_post_turn(normalise(toxic_after), 'hello world')}")

    # An empty grid on one side is a divergence, not a skip.
    empty = [("paint", ""), ("type hello world", "❯ hello world")]
    if diff_steps(base, empty, True, True):
        ok("diff FAILS when one side renders nothing (empty != skip)")
    else:
        bad("an empty grid must be a divergence")

    # Ctrl-C exit divergence is caught.
    if diff_steps(base, same, True, False):
        ok("diff FAILS when Ctrl-C exits on one side only")
    else:
        bad("an exit mismatch must be a divergence")

    # #662: the wait's FINAL evaluation runs AFTER the last pump. A predicate that only becomes
    # true inside that pump must read MET — a wait that reports the state it sampled *before* the
    # pump says "the bound expired" for a state that has just arrived, which is how a real deadline
    # gets blamed on a predicate that was in fact satisfied.
    frames, clock_t = [], [0.0]

    def _clock():
        return clock_t[0]

    def _pred_guard():
        return bool(frames) and bool(_CTRL_C_GUARD.search(frames[-1]))

    def _pump_painting(advance):
        def _p():
            clock_t[0] += advance
            frames.append("[note] Press Ctrl-C again to exit")
            return True
        return _p

    if wait_until(_pred_guard, _pump_painting(1.0), 1.0, clock=_clock):
        ok("#662: the wait's last evaluation runs AFTER the final pump "
           "(a state painted in that pump is MET, not UNMET)")
    else:
        bad("#662: a predicate satisfied by the final pump must be MET")

    # The EOF path takes the same final evaluation, not an earlier sample.
    frames2, clock2 = [], [0.0]
    if wait_until(lambda: bool(frames2) and "guard" in frames2[-1],
                  lambda: (frames2.append("guard"), False)[1], 1.0, clock=lambda: clock2[0]):
        ok("#662: a child that EOFs after painting the state still reads MET")
    else:
        bad("#662: the EOF path must re-evaluate the post-pump screen")

    # #662: the confirm guard is a CHECKED result once witnessed, not a tolerance.
    if _CTRL_C_GUARD.search("[note] Press Ctrl-C again to exit"):
        ok("#662: the confirm-guard predicate matches the committed `ctrl-c` note row")
    else:
        bad("#662: the confirm-guard predicate must match '[note] Press Ctrl-C again to exit'")
    try:
        require_exit_after_confirm(True, 8.0)
        ok("#662: a confirmed press that ends the process is accepted")
    except CtrlCExitFailed as e:
        bad(f"#662: an exit after the confirmed press must be accepted, got {e}")
    try:
        require_exit_after_confirm(False, 8.0)
        bad("#662: a unit that stays up after the confirmed press must FAIL the job")
    except CtrlCExitFailed:
        ok("#662: a unit that stays up after the confirmed press FAILS the job (not tolerated)")

    # #662 Option 1: the policy itself, both arms. A required wait that expires must RAISE (a
    # named failure, not a spent bound); a best-effort wait that expires must stay silent and let
    # the capture proceed. Without both arms the policy is a comment, not a rule.
    try:
        if require_met("turn_reply", True, 20.0, True) is True:
            ok("#662: a REQUIRED wait that is met returns True")
        else:
            bad("#662: a met required wait must return True")
    except UnmetRequiredWait as e:
        bad(f"#662: a met required wait must not raise, got {e}")
    try:
        require_met("turn_reply", False, 20.0, True)
        bad("#662: an expired REQUIRED wait must FAIL the job, not be tolerated")
    except UnmetRequiredWait as e:
        # The failure has to be actionable on its own: which wait, which cap, what was wanted.
        if ("turn_reply" in str(e) and "20" in str(e)):
            ok("#662: an expired REQUIRED wait raises naming the wait and its cap")
        else:
            bad(f"#662: the required-wait failure must name the wait and cap, got {e!r}")
    if require_met("turn_outcome", False, 20.0, False) is False:
        ok("#662: an expired BEST-EFFORT wait is tolerated and returns False")
    else:
        bad("#662: a best-effort expiry must report False without raising")

    # #662: EVERY kind of timing entry must RENDER, not just be appended. The crash this pins was
    # a shape drift, not a logic error: `_timing_line` unpacked five fields while two call sites
    # still wrote four, so pipeline 11033's tui-parity job died in 45 s with
    # `ValueError: not enough values to unpack (expected 5, got 4)` from `_timing_line`, called
    # from `_drive_once`. A unit test on the POLICY (the arms above) could not catch it, because
    # the broken entries were the ones the driver writes around the policy. So the fixture here is
    # one entry of every kind a real session produces, and the line is required to render.
    mixed = []
    _st = (1, "paint")
    record_timing(mixed, "ready", 0.11, 25.0, True, True, step=_st)    # met required wait
    record_timing(mixed, "banner", 0.00, 25.0, True, True, step=_st)   # met required wait
    _ss = (2, "submit")
    record_timing(mixed, "turn_reply", 0.11, 20.0, True, True, step=_ss)  # met required wait
    record_timing(mixed, "turn_idle", 0.00, 20.0, True, True, step=_ss)   # met required wait
    for _ in range(4):
        record_timing(mixed, "settle", 0.40, 0.6, True, False, step=_ss)  # repeated window
    _sc = (5, "ctrl-c")
    record_timing(mixed, "ctrl_c_guard", 0.11, 8.0, True, True, step=_sc)  # guard row, met
    record_timing(mixed, "exit", 0.01, 8.0, True, False, step=_sc)         # exit row
    try:
        line = timing_summary(mixed, 5, 31.4)
    except Exception as e:
        bad(f"#662: a timing line must render from every entry kind, got {type(e).__name__}: {e}")
    else:
        # Rendered AND faithful: each label present, the repeated window collapsed with its count,
        # and the caps carried. An empty line would prove nothing.
        missing = [lbl for lbl in ("ready", "banner", "turn_reply", "turn_idle", "settle",
                                   "ctrl_c_guard", "exit") if lbl + "=" not in line]
        if missing:
            bad(f"#662: the timing line dropped entries a session writes: {missing} in {line!r}")
        elif "settle=1.60sx4/0.6" not in line:
            bad(f"#662: a repeated window must collapse to total xN / cap, got {line!r}")
        elif not line.startswith("[tui_parity_gate] timing: total=31.40s steps=5 "):
            bad(f"#662: the timing line must open with total and step count, got {line!r}")
        else:
            ok("#662: a timing line renders from every entry kind (reply, settle x4, guard, exit)")

    # #662 (per-step attribution): the new contract. A session total cannot say WHICH step spent
    # the seconds, which is why 25 of 29 captures sat at a uniform 31.3-31.9 s with no owner.
    # These arms pin the attribution and, critically, that it does NOT pool across steps: pooling
    # `settle` over two steps is exactly the reading the line exists to make impossible.
    _wall = [((1, "paint"), 1.25), ((2, "submit"), 30.10), ((5, "ctrl-c"), 0.40)]
    try:
        _slines = step_timing_summary(mixed, _wall, 5)
    except Exception as e:
        bad(f"#662: per-step lines must render, got {type(e).__name__}: {e}")
    else:
        _joined = "\n".join(_slines)
        if not any(l.startswith("[tui_parity_gate] step 1/5 'paint': 1.25s ") for l in _slines):
            bad(f"#662: a step line must open with its index, label and WALL time, got {_slines!r}")
        elif not any("step 2/5 'submit': 30.10s " in l and "settle=1.60sx4/0.6" in l
                     for l in _slines):
            bad(f"#662: a step line must carry the waits recorded INSIDE that step, "
                f"got {_slines!r}")
        elif any("step 1/5 'paint'" in l and "settle=" in l for l in _slines):
            bad(f"#662: a step must not inherit another step's waits (pooled attribution), "
                f"got {_slines!r}")
        elif "ready=0.11s" not in _joined:
            bad(f"#662: the paint step's own wait must be attributed to it, got {_slines!r}")
        else:
            ok("#662: per-step lines attribute each wait to the step that took it "
               "(no pooling across steps)")

    # A wait recorded OUTSIDE the step loop must still print, by name, instead of vanishing.
    _orphan = []
    record_timing(_orphan, "startup", 0.5, 5.0, True, False, step=None)
    try:
        _olines = step_timing_summary(_orphan, [], 3)
    except Exception as e:
        bad(f"#662: an out-of-step entry must render, got {type(e).__name__}: {e}")
    else:
        if any("outside any step" in l and "startup=0.50s/5.0" in l for l in _olines):
            ok("#662: a wait recorded outside the step loop is printed, not dropped")
        else:
            bad(f"#662: an out-of-step wait must print by name, got {_olines!r}")
    # #662 step 2: THE SPLIT. The smaller window is only safe where a state-based wait has already
    # vouched for the frame, so the rule is pinned in all four directions. These arms exist so a
    # later "simplification" back to one number cannot pass: collapsing the split would put `key`
    # and `fold` on a window their unmeasured first-paint latency (1.08-1.53 s observed elsewhere)
    # can exceed, which snapshots a mid-redraw frame — the one thing this harness must never do.
    if settle_window("submit", 0.6, 0.25, True) == 0.25:
        ok("#662: a settle backed by a MET state wait takes the reduced window (0.25s)")
    else:
        bad(f"#662: a backed settle must take the reduced window, got "
            f"{settle_window('submit', 0.6, 0.25, True)}")
    for _kind in SETTLE_ALONE:
        if settle_window(_kind, 0.6, 0.25, True) == 0.6:
            ok(f"#662: `{_kind}` keeps the FULL floor — its settle is the only wait")
        else:
            bad(f"#662: `{_kind}` must keep the full settle floor, got "
                f"{settle_window(_kind, 0.6, 0.25, True)}")
    # The other half: a state wait that EXPIRED UNMET has vouched for nothing, so even a backed
    # kind falls back to the floor. Without this arm the split would shorten the window on exactly
    # the unsettled-screen case the quiet floor exists for.
    for _kind in SETTLE_AFTER_STATE:
        if settle_window(_kind, 0.6, 0.25, False) == 0.6:
            ok(f"#662: `{_kind}` falls back to the full floor when its state wait was UNMET")
        else:
            bad(f"#662: `{_kind}` must fall back to the floor on an UNMET state wait, got "
                f"{settle_window(_kind, 0.6, 0.25, False)}")
    # And the split must be DISABLEABLE (no split configured = previous behaviour everywhere),
    # so a bisect can prove the split alone is what moved a capture.
    if settle_window("submit", 0.6, None, True) == 0.6:
        ok("#662: with no split configured every kind takes the full floor (bisect knob)")
    else:
        bad("#662: a disabled split must restore the full window everywhere")
    # The two lists must partition every step kind `parse_script` accepts, or a new step kind would
    # silently land on one side by default. `wait` pumps a fixed duration and has no settle.
    _kinds = {"paint", "type", "submit", "key", "fold", "ctrl-c", "wait"}
    _covered = set(SETTLE_AFTER_STATE) | set(SETTLE_ALONE) | {"wait"}
    if _covered == _kinds:
        ok("#662: every step kind is classified for the settle split")
    else:
        bad(f"#662: the settle split does not classify these step kinds: "
            f"{sorted(_kinds - _covered)}")
    # #662 (this MR): the u7 sink reader must render the TWO lines it is looked for AND the gap
    # between them. A reader that printed the lines without their deltas would put a 30 s seam
    # next to a 0.05 s one and call them the same shape -- the exact misreading this instrument
    # exists to prevent -- so the gap is what the arm asserts, not the presence of the lines.
    _sink = (
        "2026-01-01T00:00:00.100Z [DEBUG] [#1] jack-worker-pool: claimed=1 done=0 "
        "retried=0 exhausted=0 lost=0 max_width=1\n"
        "2026-01-01T00:00:00.150Z [DEBUG] [#2] jack-fold: read-ledger sid=x files=0\n"
        "2026-01-01T00:00:30.200Z [DEBUG] [#3] jack-worker-pool: claimed=1 done=1 "
        "retried=0 exhausted=0 lost=0 max_width=1\n")
    _arc = debug_arc(_sink)
    _gaps = [ln for ln in _arc if "GAP +" in ln]
    if not _gaps:
        bad(f"#662: the sink arc must carry the delta between two lines, got {_arc!r}")
    elif not any("GAP +30.050s" in g for g in _gaps):
        bad(f"#662: the sink arc must date the 30 s seam, got {_gaps!r}")
    elif not any("jack-worker-pool:" in ln for ln in _arc):
        bad(f"#662: the sink arc dropped the line it was asked for, got {_arc!r}")
    else:
        ok("#662: the sink arc prints the pool line and the GAP that dates it (+30.050s)")
    # A sink with no pool line is a FINDING, never a crash: the instrument must not be able to
    # turn "no work was claimed" into a red job of its own.
    _none = debug_arc("2026-01-01T00:00:00.100Z [DEBUG] [#1] something else\n")
    if any("NO 'jack-worker-pool:' line" in ln for ln in _none):
        ok("#662: a sink with no pool line is reported, not raised")
    else:
        bad(f"#662: an absent pool line must be reported by name, got {_none!r}")
    # The MUTANT: the exact shape that killed job 271432 must be REFUSED by name, not unpacked
    # into a mid-capture crash. Without this arm the render above only proves the happy path.
    try:
        timing_summary([("turn_reply", 0.11, 20.0, True), ("settle", 0.4, 0.6, True, False)],
                       5, 1.0)
        bad("#662: a four-field timing entry must be refused, not rendered")
    except ValueError as e:
        if "record_timing" in str(e) and "expected 6" in str(e):
            ok("#662: a four-field timing entry is refused by name, naming the constructor")
        else:
            bad(f"#662: the shape failure must name the constructor and the arity, got {e!r}")
    except Exception as e:
        bad(f"#662: a shape failure must be a ValueError, got {type(e).__name__}: {e}")

    # #662: the confirming press must be inside Jack's window BY CONSTRUCTION, not by luck. These
    # arms model the reader's own rule (`interactive.rs:1321-1335`): a press is a double-press —
    # and so quits — iff it arrives less than `CTRL_C_EXIT_WINDOW` after the PREVIOUS press, and
    # EVERY press rewrites that clock. The failure this pins is job 271494's u8-words `capture-b`:
    # one confirming press, sent after a settle that had already spent ~0.71 s of the 800 ms window,
    # was therefore a fresh first press and exited nothing while its sibling exited in 0.02 s.
    def _is_double(prev, now):
        return now - prev < CTRL_C_EXIT_WINDOW

    # The shipped pair: press A may land inside the window (double) or outside (a fresh arm), and
    # press B, CONFIRM_GAP after A, must classify as a double-press in BOTH cases.
    for prev_age, why in ((0.30, "inside the window"),
                          (0.86, "outside the window (the failure shape)")):
        b = prev_age + CONFIRM_GAP
        if _is_double(prev_age, b):
            ok(f"#662: press B is a double-press when press A landed {why} "
               f"({CONFIRM_GAP:.2f}s after it, window {CTRL_C_EXIT_WINDOW:.2f}s)")
        else:
            bad(f"#662: press B must quit when A landed {why}; "
                f"gap {CONFIRM_GAP:.2f}s vs window {CTRL_C_EXIT_WINDOW:.2f}s")
    # The measured margin, stated honestly. Before this MR an ordinary confirming press sat ~0.71 s
    # after the first one (guard observed ~0.11 s + a 0.60 s settle floor) — INSIDE the 800 ms window
    # with only ~90 ms to spare, which is why the check passed in 133 of 134 runs and failed when one
    # late byte lengthened that settle. That thin margin is the reason this MR's split matters for
    # the EXIT check and not only for runner-minutes: `ctrl-c` is a state-backed kind, so its settle
    # now takes the reduced window ONCE THE GUARD HAS PAINTED (`guard_met`), which puts the
    # confirming press at ~0.36 s — MORE margin, not less. A press that overruns the window still
    # re-arms the clock, which is why the pair `CONFIRM_GAP` apart exists as the real guarantee.
    ordinary, margin = 0.36, CTRL_C_EXIT_WINDOW - 0.36
    if _is_double(0.0, ordinary):
        ok(f"#662: an ordinary confirming press ({ordinary:.2f}s) is INSIDE the window — "
           f"{margin * 1000:.0f}ms of margin after the state-backed settle split")
    else:
        bad(f"#662: an ordinary confirming press ({ordinary:.2f}s) classifies as a fresh press; "
            f"the failure would then be universal, not intermittent, so the model is wrong")
    # The MUTANT: the shape that failed job 271494 — the settle overran the margin — must classify
    # as a FRESH first press, which is the observed non-exit. If this arm ever reads as a
    # double-press, the two arms above are describing a window that always passes and prove nothing.
    if _is_double(0.0, CTRL_C_EXIT_WINDOW + 0.06):
        bad("#662: a press past the window must classify as a fresh first press, not a "
            "double-press; the arms no longer model the failure")
    else:
        ok("#662: a confirming press that overruns the window is a FRESH first press — "
           "the exact non-exit that failed job 271494")
    # And the margin itself: the pair must not sit so close to the window that jitter reopens it.
    if CONFIRM_GAP * 2 <= CTRL_C_EXIT_WINDOW:
        ok(f"#662: the confirm gap ({CONFIRM_GAP:.2f}s) leaves "
           f"{CTRL_C_EXIT_WINDOW - CONFIRM_GAP:.2f}s of margin below the window")
    else:
        bad(f"#662: the confirm gap ({CONFIRM_GAP:.2f}s) must stay well below the "
            f"{CTRL_C_EXIT_WINDOW:.2f}s window or the pair is itself a race")

    # The child INHERITS the caller's environment (a hard whitelist made the oracle unlaunchable:
    # no PATH for `bun`, no CLAUDE_LOCAL_NO_AUTO_UPDATE → wrapper tried to rebuild → exit before
    # paint → INVALID). Overrides apply on top; everything else survives.
    ce = child_env(
        {"PATH": "/home/u/.bun/bin:/usr/bin", "CLAUDE_LOCAL_NO_AUTO_UPDATE": "1", "HOME": "/home/u"},
        {"TERM": "xterm-256color", "HOME": "/home/u"})
    if (ce["PATH"] == "/home/u/.bun/bin:/usr/bin" and ce["CLAUDE_LOCAL_NO_AUTO_UPDATE"] == "1"
            and ce["TERM"] == "xterm-256color"):
        ok("child env inherits the caller's PATH/toggles and applies the gate's overrides")
    else:
        bad(f"child env must inherit the parent environment: {ce}")

    # Model reply wording is masked (nondeterministic); a MISSING reply block still diverges.
    if normalise("● Hello. Ready.") == normalise("● Hi! What next?") == ["● <REPLY>"]:
        ok("normalise masks the model's reply wording")
    else:
        bad(f"reply wording should be masked, got {normalise('● Hello. Ready.')}")
    if diff_steps([("submit", "● Hello")], [("submit", "")], True, True):
        ok("a missing reply block still diverges")
    else:
        bad("a missing reply block must be a divergence")

    # Launcher banner lines are process noise, not UI: dropped without hiding screen content.
    if normalise("[beast-sage] enabled — effort=high") == [] and normalise("[peering] on") == []:
        ok("normalise drops the reference wrapper's launcher banner")
    else:
        bad("the launcher banner must be masked as process noise")

    # A WRAPPED reply's continuation rows are part of the masked model text; the status bar that
    # follows the block is NOT (it is UI). Measured: a two-line greeting vs a one-line greeting
    # made reference-vs-reference fail on the continuation row.
    wrapped = "● Hello. Working directory is /x on branch main, with a modified\n  y. What next?\n\n  ⏵⏵ bypass permissions on"
    if normalise(wrapped) == ["● <REPLY>", "  ⏵⏵ bypass permissions on"]:
        ok("normalise drops a wrapped reply continuation and keeps the status bar")
    else:
        bad(f"reply continuations must be dropped, status kept: {normalise(wrapped)}")
    if normalise("● one line") != normalise("● one line\n  leaked second line"):
        bad("a continuation row was wrongly kept as content")
    else:
        ok("a reply block's continuation rows collapse into the masked block")

    # The launcher preamble is dropped WHOLE, including its wrapped continuation rows (which carry
    # no `[tag]` prefix) — the grid starts at the first row of the UI.
    pre = "[beast-sage] a long line\nALL=0)\n[peering] x\nmore text\n╭──╮\n│ ❯ │"
    if normalise(pre) == ["╭──╮", "│ ❯ │"]:
        ok("normalise drops the launcher preamble's wrapped rows, keeping the UI")
    else:
        bad(f"the launcher preamble must be dropped whole: {normalise(pre)}")
    # ...but a grid with NO launcher keeps its transcript above the composer. Slicing at the first
    # `❯` unconditionally made a rendered turn look like an empty screen (measured on Jack).
    uut = "jack · m · /x · main\n  you ▸ hello world\n jack ▸ PARITYOK\n\n❯ \n↑↓ scroll"
    if normalise(uut) == ["<BANNER>", "  you ▸ hello world",
                          " jack ▸ PARITYOK", "❯", "<HINTS>"]:
        ok("a grid without a launcher keeps its transcript above the composer")
    else:
        bad(f"a unit's transcript must not be sliced away: {normalise(uut)}")

    # #295/U5: Jack's header must never fuse into a rule, and the gate must be able to SAY so.
    # The old mask collapsed `jack────…` to `<BANNER>` alongside the identity header, which made
    # this gate blind to exactly the shape the issue measured — a regression would have been
    # normalised away and stayed green. Only the `jack · …` header is masked now, so a fused rule
    # survives into the compared grid and a divergence below it is a real red.
    fused = "jack · m · /x · main\njack────\n  you ▸ hello world\n❯ \n↑↓ scroll"
    normalised_fused = normalise(fused)
    if "jack────" in normalised_fused:
        ok("a header fused into a rule is NOT masked away (the #295/U5 regression stays visible)")
    else:
        bad(f"a fused `jack────…` rule must reach the compared grid: {normalised_fused}")
    if diff_steps([("paint", "jack · m · /x\n❯ \n↑↓ scroll")],
                  [("paint", fused)], None, None):
        ok("the fused rule diverges from a clean header")
    else:
        bad("a rule fused into the header was swallowed by normalisation")

    # The startup banner is a DECLARED non-comparison region: framed welcome box on the reference,
    # one-line identity header on Jack. Each collapses to one marker so the rows below align.
    ref_banner = "╭─── claude-local ───╮\n│ Welcome back!      │\n│  logo              │\n╰────────────────────╯\n❯ \n↑↓ scroll"
    if normalise(ref_banner) == ["<BANNER>", "❯", "<HINTS>"]:
        ok("normalise collapses the reference's welcome box to one banner marker")
    else:
        bad(f"the reference welcome box must collapse to <BANNER>: {normalise(ref_banner)}")
    # A boxed component that is NOT row 0 (a permission prompt drawn with ╭) must not be swallowed.
    prompt = "jack · m · /x · main\n╭─ Allow? ─╮\n│ [1] Yes  │\n╰──────────╯\n❯ "
    if normalise(prompt) == ["<BANNER>", "╭─ Allow? ─╮", "│ [1] Yes  │", "╰──────────╯", "❯"]:
        ok("a later boxed prompt is not swallowed as a banner")
    else:
        bad(f"only the opening banner may be collapsed: {normalise(prompt)}")
    # The declared divergence must not hide the grid: different banners + a different composer row
    # still diverge, and equal banners + equal grid are parity.
    if diff_steps([("paint", ref_banner)], [("paint", prompt.replace("╭─ Allow? ─╮", "❯"))], None, None):
        ok("masking the banner still compares the grid below it")
    else:
        bad("a grid difference below the banner was swallowed")
    if diff_steps([("paint", ref_banner)], [("paint", "jack · x\n❯ \n↑↓ scroll")], None, None) == []:
        ok("two different product banners with the same grid are parity")
    else:
        bad("declared banner divergence must not fail parity")
    # The banner's PRESENCE is HOME state, not the implementation: measured, the same reference
    # binary shows the welcome box on its first run per `HOME` and not on later runs. A recorded
    # baseline therefore must not diverge against a returning-user launch of that same oracle.
    if diff_steps([("paint", ref_banner)], [("paint", "❯ \n↑↓ scroll")], None, None) == []:
        ok("a banner on one side only is NOT a divergence (declared non-comparison region)")
    else:
        # Hoisted out of the f-string: a backslash inside an f-string expression part is a
        # SyntaxError before Python 3.12 (PEP 701), and the CI gate image runs 3.11.
        got = diff_steps([("paint", ref_banner)], [("paint", "❯ \n↑↓ scroll")], None, None)
        bad(f"banner presence (HOME state) must not fail parity: {got}")

    # The reference pads the prompt with NBSP (measured); NBSP is a rendering artifact, a space is
    # legible content. The hint/status row is product copy on both sides -> one marker.
    nbsp_pad = normalise("❯\u00a0hello world")
    if nbsp_pad == ["❯ hello world"]:
        ok("normalise maps the reference's NBSP prompt pad to a space")
    else:
        # Hoisted: a \u escape inside an f-string expression part is a SyntaxError before
        # Python 3.12 (PEP 701), and the CI gate image runs 3.11.
        bad(f"NBSP pad must normalise to a space: {nbsp_pad}")
    if normalise("  ? for shortcuts                ● high ·") == ["<HINTS>"] and \
            normalise("↑↓ scroll · / cmds · ⇥ complete · ^C cancel · ^D exit") == ["<HINTS>"] and \
            normalise("starting…") == ["<HINTS>"]:
        ok("normalise collapses the composer hint/status row to one marker")
    else:
        bad("the hint/status row must collapse to <HINTS>")
    # #513: the starting marker is ROW-anchored — a reply that merely mentions "starting" is
    # elsewhere on the grid and must stay content, not be swallowed as chrome.
    if normalise("jack ▸ Starting the server now") == ["jack ▸ Starting the server now"]:
        ok("the `starting…` marker does not mask transcript content")
    else:
        bad("row-anchored `starting…` masking caught transcript content")
    if diff_steps([("paint", "❯\n────────\n  ? for shortcuts")],
                  [("paint", "❯\n────────\n  ↑↓ scroll")], None, None) == []:
        ok("two different hint rows with the same composer row are parity")
    else:
        bad("declared hint-copy divergence must not fail parity")
    if diff_steps([("paint", "❯\n  ? for shortcuts")], [("paint", "❯")], None, None):
        ok("a side rendering NO hint row still diverges")
    else:
        bad("<HINTS> must not be fabricated for a side with no hint row")

    # Jack's right-aligned mode chip is chrome; typed echo left of it is content. A run of spaces
    # inside typed text must NOT be mistaken for a chip, and an unknown chip must stay visible.
    if normalise("❯ hello world                                             default") == ["❯ hello world"]:
        ok("normalise masks the composer's right-aligned mode chip")
    else:
        bad(f"the mode chip must be masked: {normalise('❯ hello world' + ' '*45 + 'default')}")
    if normalise("❯ hello world" + " " * 21 + "default permissions") == ["❯ hello world"]:
        ok("normalise masks the spelled-out mode chip (#295 U4)")
    else:
        bad(
            "the spelled-out mode chip must be masked: "
            f"{normalise('❯ hello world' + ' ' * 21 + 'default permissions')}"
        )
    if normalise("❯ keep  these  spaces       word") == ["❯ keep  these  spaces       word"]:
        ok("typed text with runs of spaces is not mistaken for a chip")
    else:
        bad(f"typed interior spaces were eaten: {normalise('❯ keep  these  spaces       word')}")
    if normalise("❯ x       frozenmode") == ["❯ x       frozenmode"]:
        ok("an unlisted chip stays VISIBLE (gate goes red, never a silent mask)")
    else:
        bad("an unknown chip must not be masked")

    # The reference's right-aligned model chip is timing-dependent chrome; a reply row at column 0
    # that happens to contain ` · ` is content and must survive.
    if normalise("                                         ● high · /effort") == ["<HINTS>"]:
        ok("normalise masks the right-aligned model chip")
    else:
        bad(f"the model chip must be masked: {normalise('    ● high · /effort')}")
    if normalise("● a reply with · a middle dot") == ["● <REPLY>"]:
        ok("a reply row is still content, not a status chip")
    else:
        bad("a reply row was mistaken for a status chip")

    # The MCP supervisor's startup verdict is environment, not TUI: it appears on whichever side
    # won the startup race (measured: one side only).
    if normalise("  ⏵⏵ bypass · esc to interrupt   1 MCP server failed · /mcp") == \
            normalise("  ⏵⏵ bypass · esc to interrupt"):
        ok("normalise masks the transient MCP startup verdict")
    else:
        bad("the MCP startup verdict must be masked as environment noise")

    # A recorded baseline round-trips, and a missing step is a hard error — never a vacuous PASS.
    with tempfile.TemporaryDirectory() as td:
        st = [("paint", ""), ("type hello world", "")]
        grids = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯ hello world")]
        record_baseline(td, st, grids, "oracle", False)
        if diff_steps(load_baseline(td, st), grids, None, None) == []:
            ok("record -> load round-trips as parity (the recorded oracle form)")
        else:
            bad(f"a recorded baseline must match itself: "
                f"{diff_steps(load_baseline(td, st), grids, None, None)}")
        os.remove(_step_file(td, "paint"))
        try:
            load_baseline(td, st)
            bad("a missing baseline step must not load")
        except SystemExit as e:
            if e.code == 2:
                ok("a missing baseline step is exit 2, not a skip")
            else:
                bad(f"a missing baseline step must exit 2 for the CI wrapper, got {e.code}")

    # The #295 capture: the window is a PARAMETER (the 120x40 oracle path must stay untouched),
    # the record writer puts it in the manifest, and --diff names the STEP and ROW that moved.
    with tempfile.TemporaryDirectory() as td:
        before_dir = os.path.join(td, "before")
        after_dir = os.path.join(td, "after")
        st = [("paint", ""), ("type hello world", "")]
        before = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯ hello world")]
        record_baseline(before_dir, st, before, "jack", True, cols=160, rows=40)
        with open(os.path.join(before_dir, "manifest.json")) as f:
            m = json.load(f)
        if m["window"] == [160, 40]:
            ok("a capture records the 160x40 window in its manifest")
        else:
            bad(f"capture manifest window should be [160, 40]: {m['window']}")
        if m.get("raw_steps") is True and \
                os.path.exists(_raw_step_file(before_dir, "type hello world")):
            ok("the manifest's raw_steps is backed by files on disk")
        else:
            bad(f"raw_steps must be true only with sidecars present: {m.get('raw_steps')!r}")
        record_baseline(after_dir, st, before, "jack", True, cols=160, rows=40)
        window, results = compare_captures(before_dir, after_dir)
        if window == [160, 40] and all(not d for _, _, d in results):
            ok("two identical captures diff clean at 160x40")
        else:
            bad(f"identical captures must not differ: {results}")
        # The RAW sidecar: normalisation is lossy by design (it masks banners, collapses the reply
        # block, drops wrapped continuations), so it can never witness what was PAINTED. The writer
        # keeps the pyte display verbatim beside each normalised step.
        raw_fn = _raw_step_file(before_dir, "type hello world")
        if os.path.exists(raw_fn):
            ok("a capture writes a <step>.raw.txt sidecar beside the normalised grid")
        else:
            bad(f"a capture must write {raw_fn!r}")
        with open(raw_fn) as f:
            raw_text = f.read()
        if raw_text == "❯ hello world":
            ok("the raw sidecar is the rendered text verbatim (rows joined, no terminator)")
        else:
            bad(f"the raw sidecar must be the grid verbatim: {raw_text!r}")
        # Blank rows are ROWS: an internal empty line must survive, or the layout below it shifts.
        # (normalise drops it; that is exactly why the sidecar exists.)
        blank_dir = os.path.join(td, "blank")
        record_baseline(blank_dir, [("paint", "")], [("paint", "a\n\nb")], "jack", True)
        with open(_raw_step_file(blank_dir, "paint")) as f:
            if f.read() == "a\n\nb":
                ok("an internal blank row stays an empty line in the raw grid")
            else:
                bad("an internal blank row must survive in the raw grid")
        with open(_step_file(before_dir, "type hello world")) as f:
            norm_text = f.read()
        if norm_text == "\n".join(normalise("❯ hello world")) + "\n":
            ok("the normalised step stays byte-unchanged by the sidecar")
        else:
            bad(f"the normalised step must not change: {norm_text!r}")
        # The perturbed-grid control — the whole reason for the sidecar. A grid carrying a REAL
        # call row and one carrying a plain reply normalise to the SAME rows, so a layout assert
        # written against a normalised file can never see the call row. Raw keeps it.
        call = "● Read(long-tool-result.json)\n  ⎿ 1012 chars\n jack ▸ PARITYOK"
        plain = "● Hello there\n jack ▸ PARITYOK"
        if normalise(call) == normalise(plain):
            ok("normalise erases a real tool-call row (a masked grid cannot witness layout)")
        else:
            bad(f"expected the call row masked away: {normalise(call)} vs {normalise(plain)}")
        call_dir = os.path.join(td, "call")
        record_baseline(call_dir, [("submit", "")], [("submit", call)], "jack", True)
        with open(_raw_step_file(call_dir, "submit")) as f:
            call_raw = f.read()
        if call_raw == call and "Read(long-tool-result.json)" in call_raw:
            ok("the raw sidecar keeps the call row the normalised grid erased")
        else:
            bad(f"the raw sidecar must keep the call row verbatim: {call_raw!r}")
        # The U6 block SHAPE. These rows are PREFIXES of the measured grids (the full rows are 160
        # columns wide) taken from the job artifacts, so the accept arm and the REJECT arm are
        # measured, not imagined; a rule nobody watches reject is the
        # printed-shape-with-a-green-job failure again. Verified on the artifacts themselves:
        # 87311's capture and capture-b both reject, 87252's both accept.
        folded_rows = [
            "● Read(/tmp/tui-parity-fixture/long-tool-result.json)",
            '  ⎿  {"matches":["crates/jack-tui/src/tool_render.rs:1:0","crates/jack-tui/src/tool_render.rs:2:',
            '     0","crates/jack-tui/src/tool_render.rs:3:0","crates/jack-tui/src/tool_render.rs:4:0","crates/jac … +825 chars',
            "",
            " jack ▸ PARITYOK",
        ]
        flush_rows = [
            "● Read(/tmp/tui-parity-fixture/long-tool-result.json)",
            "  ⎿",
            '{"matches":["crates/jack-tui/src/tool_render.rs:1:0","crates/jack-tui/src/tool_render.rs:2:0","crates/jack-tui/src/tool_render.rs:3:0","crates/jack-tui/src/tool',
            "",
            " jack ▸ PARITYOK",
        ]
        good_ok, why_good = check_tool_block(folded_rows)
        if good_ok:
            ok("the tool-block rule ACCEPTS the measured post-fold grid")
        else:
            bad(f"the post-fold grid must pass the tool-block rule: {why_good}")
        bad_ok, why_bad = check_tool_block(flush_rows)
        if not bad_ok:
            ok(f"the tool-block rule REJECTS the measured pre-fold grid ({why_bad})")
        else:
            bad("the pre-fold flush-left grid must be rejected — the rule is blind")
        # Each defect ALONE must fire, so one collapsed check cannot hide another.
        if not check_tool_block([folded_rows[0], "  ⎿", folded_rows[2], ""])[0]:
            ok("a ⎿ lead-in carrying no payload is rejected on its own")
        else:
            bad("a glyph-only lead-in must be rejected on its own")
        if not check_tool_block([folded_rows[0], folded_rows[1],
                                 '0","x" … +825 chars', ""])[0]:
            ok("a continuation row at column 0 is rejected on its own")
        else:
            bad("a flush-left continuation must be rejected on its own")
        if not check_tool_block([folded_rows[0], folded_rows[1], '     "x"', ""])[0]:
            ok("a long result with no … +N chars marker is rejected on its own")
        else:
            bad("a missing truncation marker must be rejected on its own")
        # The #319 LAYER shape, sampled verbatim from the raw grid of p6636 job 99759 @ 79950fa5
        # (rows 2/4/5/6 of submit.raw.txt). It has no `⎿` lead-in: the long fixture is collapsed
        # into the call row's `· 2 lines` tail and the reply is a separate `│ …` layer.
        layer_rows = [
            "operator@jack ❯ read the long tool result fixture",
            "» read /tmp/tui-parity-fixture/long-tool-result.json  ✔ ok 0.0s · 2 lines",
            "[jack] 00:00:00Z",
            "│ PARITYOK",
            "",
        ]
        layer_ok, why_layer = check_tool_block(layer_rows)
        if layer_ok:
            ok("the tool-block rule ACCEPTS the measured #319 layer grid")
        else:
            bad(f"the #319 layer grid must pass the tool-block rule: {why_layer}")
        # Planted negative: a layer call that DOES flood the pane with its payload must still fail,
        # so accepting the new shape never means accepting a flush-left dump.
        layer_flood = [
            layer_rows[1],
            '{"matches":["crates/jack-tui/src/tool_render.rs:1:0","crates/jack-tui/src/tool_render.rs:2:0"]',
            "",
        ]
        if not check_tool_block(layer_flood)[0]:
            ok("a layer call painting its payload flush-left is rejected")
        else:
            bad("a layer call must not pass while its payload floods the grid")
        # The call row must carry its collapsed tail; without it the row is not the measured shape.
        if not check_tool_block(["» read /tmp/x", "", ])[0]:
            ok("a » call row with no result tail is rejected on its own")
        else:
            bad("a » call row without a · N lines tail must be rejected")
        # The #795 toxic DEFAULT shape, sampled verbatim from the raw grid of CI pipeline
        # 47601481143 job tui-parity (rows 30-32 of the `capture-u6` submit sidecar) — the exact
        # grid the rule red on with "no tool-call row". `toxic` is the default since #795, so this
        # is the shape most captures will actually carry; the arm exists so the third known shape
        # cannot be dropped again without a red self-test.
        toxic_rows = [
            "[00:00] <sniffski> read the long tool result fixture",
            "[00:00] -:- jack reads: /tmp/tui-parity-fixture/long-tool-result.json   [ok 0.0s]",
            "[00:00] <jack>",
            "               PARITYOK",
            "",
        ]
        toxic_ok, why_toxic = check_tool_block(toxic_rows)
        if toxic_ok:
            ok("the tool-block rule ACCEPTS the measured -:- default-theme grid")
        else:
            bad(f"the -:- grid must pass the tool-block rule: {why_toxic}")
        # Planted negatives, one per thing the -:- arm asserts: the verdict tag, and a payload that
        # floods the pane, so widening to a new lead never means accepting a dump or a tagless row.
        if not check_tool_block([
            toxic_rows[0],
            "[00:00] -:- jack reads: /tmp/tui-parity-fixture/long-tool-result.json",
            toxic_rows[2], "", ])[0]:
            ok("a -:- call row with no verdict tag is rejected on its own")
        else:
            bad("a -:- call row without an [ok …] tag must be rejected")
        if not check_tool_block([
            toxic_rows[0],
            "[00:00] -:- jack runs: cargo test   [ok 0.4s]",
            '{"matches":["crates/jack-tui/src/tool_render.rs:1:0"]',
            "", ], tool="Bash")[0]:
            ok("a -:- call painting its payload flush-left is rejected")
        else:
            bad("a -:- call must not pass while its payload floods the grid")
        # The toxic FOLD side: the same block expanded hangs at column 5, so the fold rule must
        # accept it and must still reject the collapsed grid it just passed the block rule on.
        toxic_folded = [
            toxic_rows[0],
            "[00:00] -:- jack reads: /tmp/tui-parity-fixture/long-tool-result.json   [ok 0.0s]",
            '  ↳  {"matches":["crates/jack-tui/src/tool_render.rs:1:0","crates/jack-tui/src/tool_',
            '     render.rs:2:0","crates/jack-tui/src/tool_render.rs:3:0"] … +825 chars',
            toxic_rows[2], toxic_rows[3], "",
        ]
        try:
            rc, why = check_folded_block(toxic_folded)
            if rc:
                ok("the fold rule ACCEPTS the measured -:- expanded block")
            else:
                bad(f"the -:- expanded block must pass the fold rule: {why}")
            if not check_folded_block(toxic_rows)[0]:
                ok("the fold rule REJECTS the -:- collapsed grid")
            else:
                bad("a COLLAPSED -:- grid passed the fold rule — the rule is blind")
            if not check_folded_block(toxic_folded[:2] + [toxic_rows[2], toxic_rows[3], ""])[0]:
                ok("the fold rule rejects a -:- row carrying no verdict tag")
            else:
                bad("a -:- fold row with no [ok …] tag must be rejected")
        except NameError:
            bad("check_folded_block is not defined")
        # The U6 FOLD rule. The REJECT arm is measured: these rows are the committed collapsed grid
        # from `capture-160x40-u6/002-main-g3caea861/submit.raw.txt` (rows 29-31), i.e. a capture
        # that never expanded. The ACCEPT arm is DERIVED from the renderer's own constants
        # (`TOOL_RESULT`, `TOOL_RESULT_CONT`, `ROW_SHOW`) and has NOT been observed in a pty grid
        # yet — the first `fold` artifact is what confirms it. Said plainly rather than implying
        # both sides were measured: the reject side is what guards against a vacuous green today.
        collapsed_grid = [
            "operator@jack ❯ read the long tool result fixture",
            "» read /tmp/tui-parity-fixture/long-tool-result.json  ✔ ok 0.0s · 2 lines",
            "[jack] 00:00:00Z",
            "│ PARITYOK",
            "",
        ]
        folded_grid = [
            "operator@jack ❯ read the long tool result fixture",
            "▶ read /tmp/tui-parity-fixture/long-tool-result.json  ✔ ok 0.0s · 2 lines",
            '  ⎿  {"matches":["crates/jack-tui/src/tool_render.rs:1:0","crates/jack-tui/src/tool_',
            '     render.rs:2:0","crates/jack-tui/src/tool_render.rs:3:0"] … +825 chars',
            "[jack] 00:00:00Z",
            "│ PARITYOK",
            "",
        ]
        try:
            rc, why = check_folded_block(folded_grid)
            if rc:
                ok("the fold rule ACCEPTS a hanging-indent expanded block")
            else:
                bad(f"the derived expanded block must pass the fold rule: {why}")
        except NameError:
            bad("check_folded_block is not defined")
        try:
            rc, why = check_folded_block(collapsed_grid)
            if not rc:
                ok(f"the fold rule REJECTS the measured collapsed grid ({why})")
            else:
                bad("a COLLAPSED grid passed the fold rule — the rule is blind")
        except NameError:
            bad("check_folded_block is not defined")
        # Each fold defect ALONE must fire, so one collapsed arm cannot hide another.
        for name, rows in (
            ("a continuation at column 0", [
                folded_grid[0], folded_grid[1], folded_grid[2],
                'render.rs:2:0"] … +825 chars', ""]),
            ("a missing … +N chars marker", [
                folded_grid[0], folded_grid[1], folded_grid[2], '     "x"', ""]),
            ("a ⎿ lead-in with no payload", [
                folded_grid[0], folded_grid[1], "  ⎿", "     x", ""]),
        ):
            try:
                if not check_folded_block(rows)[0]:
                    ok(f"the fold rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_folded_block is not defined")
        # The #295/U1 reasoning rule. Its whole value is the NEGATIVE arm: a pill row alone is
        # satisfied by a renderer that draws the pill AND floods the text beneath it, which is the
        # defect U1 exists to rule out. So accept the collapsed shape, then reject each defect on
        # its own — no pill, two pills, the expanded prefix, and the reasoning text itself.
        collapsed_thought = [
            "operator@jack ❯ think about it first",
            "  \u25b8 thought 0s",
            "[jack] 00:00:00Z",
            "│ PARITYOK",
            "",
        ]
        try:
            rc, why = check_reasoning_collapsed(collapsed_thought)
            if rc:
                ok("the reasoning rule ACCEPTS a single collapsed pill row")
            else:
                bad(f"a collapsed reasoning grid must pass the rule: {why}")
        except NameError:
            bad("check_reasoning_collapsed is not defined")
        leaked_row = "  \u22ef " + MOCK_THINKING[:40]
        for name, rows in (
            ("no pill row at all", [
                collapsed_thought[0], "[jack] 00:00:00Z", "│ PARITYOK", ""]),
            ("two pill rows (per-line flood)", [
                collapsed_thought[0], "  \u25b8 thought 0s", "  \u25b8 thought 0s",
                "[jack] 00:00:00Z", ""]),
            ("the expanded thought prefix", [
                collapsed_thought[0], "  \u25b8 thought 0s", leaked_row, ""]),
            ("the reasoning text printed inline", [
                collapsed_thought[0], "  \u25b8 thought 0s",
                "  the reasoning was " + MOCK_THINKING[:40], ""]),
        ):
            try:
                if not check_reasoning_collapsed(rows)[0]:
                    ok(f"the reasoning rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_reasoning_collapsed is not defined")
        # The rule keys on the reasoning TEXT, so it must be sensitive to the constant the mock
        # actually serves: the probe is a slice of `MOCK_THINKING`, and a rule that no longer sees a
        # served body would pass a grid that flooded it.
        if check_reasoning_collapsed([MOCK_THINKING[:60]])[0] is False:
            ok("the reasoning rule fires on a grid that is nothing but the served reasoning")
        else:
            bad("a grid consisting only of the reasoning text must be rejected")
        # ── #295/U4: the bottom chrome names the mode in words and advertises its key ────────
        # The POSITIVE grid is the shape a settled capture actually draws: a right-aligned worded
        # chip on the composer row and the hint row below it. `footer_chrome` is built rather than
        # pasted so the width-dependent right alignment is not a magic number here.
        footer_chrome = [
            "operator@jack \u276f hello world",
            "[jack] 00:00:00Z",
            "\u2502 PARITYOK",
            "",
            " " * 140 + _MODE_CHIP_LABEL,
            "\u2500" * 150,
            "\u2191\u2193 scroll \u00b7 / cmds \u00b7 \u21e5 complete \u00b7 ^O expand \u00b7 "
            + _FOOTER_MODE_KEY + " \u00b7 ^C cancel \u00b7 ^D exit",
        ]
        try:
            rc, why = check_footer_names_mode(footer_chrome)
            if rc:
                ok("the footer rule ACCEPTS a worded chip plus the mode-cycle hint")
            else:
                bad(f"a settled grid with a worded chip must pass the rule: {why}")
        except NameError:
            bad("check_footer_names_mode is not defined")
        # Each negative arm isolates ONE defect, so a rule that only checked the chip, or only the
        # footer, is caught by the arm it ignores.
        for name, rows in (
            ("the bare wire token as the chip", [
                r.replace(_MODE_CHIP_LABEL, _MODE_CHIP_BARE) for r in footer_chrome]),
            ("no mode-cycle hint in the footer", [
                r.replace(_FOOTER_MODE_KEY, "") for r in footer_chrome]),
            ("no composer row at all", footer_chrome[1:4]),
        ):
            try:
                if not check_footer_names_mode(rows)[0]:
                    ok(f"the footer rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_footer_names_mode is not defined")
        # The chip arm must fire on the BARE token specifically, not merely report "no chip": the
        # two messages route a reader to different places (renderer regression vs a capture that
        # never drew a composer), and an earlier draft could not tell them apart.
        try:
            _, bare_why = check_footer_names_mode([
                r.replace(_MODE_CHIP_LABEL, _MODE_CHIP_BARE) for r in footer_chrome])
            _, absent_why = check_footer_names_mode(footer_chrome[1:4])
            if "bare mode token" in bare_why and "bare mode token" not in absent_why:
                ok("the footer rule distinguishes a bare token from an absent composer")
            else:
                bad(f"bare-token and absent-composer reasons must differ: {bare_why!r} vs "
                    f"{absent_why!r}")
        except NameError:
            bad("check_footer_names_mode is not defined")
        # ── #295/U3: a FAILED turn draws the CAUSE, not a bare verdict ────────────────────────
        # The POSITIVE frame is the shape a settled capture draws, with the cause on the frame's
        # LAST row — the status chunk (`tui.rs:4494`), which is where row 39 of the committed
        # `capture-160x40-u6/002-main-g3caea861/submit.raw.txt` carries the §10.2 sentence. The
        # sentinel is spliced from the gate's own constant, so this arm cannot pass against text
        # the mock does not serve.
        u3_ok = [
            "operator@jack \u276f hello world",
            _SPEAKER_JACK + " 00:00:00Z",
            "\u2500" * 40,
            "\u276f ",
            "\u2500" * 40,
            "provider: HTTP " + str(MOCK_FAULT_CODE) + " Bad Request: "
            + MOCK_FAULT_SENTINEL,
        ]
        try:
            rc, why = check_fail_reason(u3_ok)
            if rc:
                ok("the failure rule ACCEPTS a status row carrying the provider's cause")
            else:
                bad(f"a failed turn whose status row names the cause must pass the rule: {why}")
        except NameError:
            bad("check_fail_reason is not defined")
        # The cause may instead sit in the TRANSCRIPT notice (`[error] ` from `UiEvent::Error`),
        # because at 160 columns the sentence is ~183 characters and only the wrapping transcript
        # paints it whole. An accept arm for that depth is load-bearing: without it the rule could
        # be reading the status row only, and would red on a correct render.
        u3_notice_ok = [
            "operator@jack \u276f hello world",
            "[error] provider: HTTP " + str(MOCK_FAULT_CODE) + " Bad Request: "
            + MOCK_FAULT_SENTINEL,
            "the rest of the wrapped cause",
            "",
            _SPEAKER_JACK + " 00:00:00Z",
            "\u2500" * 40,
            "\u276f ",
            "\u2500" * 40,
            _MODE_CHIP_BARE + " permissions",
        ]
        try:
            rc, why = check_fail_reason(u3_notice_ok)
            if rc:
                ok("the failure rule ACCEPTS a cause painted in the transcript notice")
            else:
                bad(f"a cause carried by the `[error]` notice must pass the rule: {why}")
        except NameError:
            bad("check_fail_reason is not defined")
        # Each negative arm isolates ONE defect, and each names its own cause, because they send a
        # reader to different places. The bare-verdict arm is the one that earns the rule: it IS
        # the pre-fix shape — `StopReason::footer()`'s Error arm, the generic `failed`, drawn where
        # `TurnOutcome::failure_detail` should have put the cause.
        for name, rows in (
            ("the bare verdict with no cause",
             ["operator@jack \u276f hi", _SPEAKER_JACK + " 00:00:00Z", "\u276f ", "failed"]),
            ("no failed-turn row at all",
             ["operator@jack \u276f hi", _SPEAKER_JACK + " 00:00:00Z", "\u2502 PARITYOK", ""]),
            # The clipping arm's row must carry MORE than the probe (`_FAULT_MIN_PREFIX`) and LESS
            # than the sentinel — that gap is the whole shape. `[:20]` sits inside it by the
            # length invariant asserted below, so this frame is derived, not a lucky paste.
            ("the cause truncated past the pane",
             ["operator@jack \u276f hi", "[error] provider: HTTP 400 " + MOCK_FAULT_SENTINEL[:20],
              "", "\u276f "]),
            ("a failure named, but a different one",
             ["operator@jack \u276f hi", "[error] provider: connection refused", "", "\u276f "]),
            ("the verdict kept beside a cause held elsewhere",
             ["[error] provider: " + MOCK_FAULT_SENTINEL, "", "\u276f ", "failed"]),
        ):
            try:
                if not check_fail_reason(rows)[0]:
                    ok(f"the failure rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_fail_reason is not defined")
        # The four causes must be DISTINGUISHABLE, not merely "rejected": a rule reporting the
        # generic reason for the bare-verdict shape would send a reader to the capture when the
        # defect is in the detail path, which is the case this whole row exists for.
        try:
            _, bare_why = check_fail_reason(
                ["[jack] 00:00:00Z", "\u276f ", "failed"])
            _, clip_why = check_fail_reason(
                ["[error] provider: " + MOCK_FAULT_SENTINEL[:20], "", "\u276f "])
            _, absent_why = check_fail_reason(
                ["[error] provider: connection refused", "", "\u276f "])
            _, absentrow_why = check_fail_reason(
                ["[jack] 00:00:00Z", "\u2502 PARITYOK", ""])
            if ("bare verdict" in bare_why and "TRUNCATED" in clip_why
                    and "cannot witness U3" in absentrow_why
                    and "bare verdict" not in absent_why):
                ok("the failure rule tells a bare verdict, a truncation and an absent cause apart")
            else:
                bad(f"the failure refusals must name different causes: {bare_why!r} vs "
                    f"{clip_why!r} vs {absent_why!r} vs {absentrow_why!r}")
        except NameError:
            bad("check_fail_reason is not defined")
        # The rule reads its whole case from the SERVED text, so it must be sensitive to the
        # constant the mock actually delivers: the probe a truncated cause is caught by is a
        # prefix of `MOCK_FAULT_SENTINEL`, and the body must really carry that phrase. This mirrors
        # the existing fault arms (`MOCK_FAULT_CODE`, the reply-token check, the error shape)
        # rather than restating them — what it adds is the tie between the judge and the BODY.
        try:
            served = json.loads(MOCK_FAULT_BODY.decode())["error"]["message"]
            if MOCK_FAULT_SENTINEL in served:
                ok("the failure sentinel is a slice of the message the fault body really serves")
            else:
                bad(f"the sentinel {MOCK_FAULT_SENTINEL!r} is not in the served message "
                    f"{served!r}: the judge would assert text no capture can draw")
        except (ValueError, KeyError, TypeError):
            bad("the fault body is not the error shape the sentinel arm reads")
        # And the sentinel must be long enough for the truncation probe to mean anything: a
        # one-word sentinel would make `[:12]` the whole phrase, so a CLIPPED cause would read as
        # a drawn one and arm (3) would be dead code.
        if len(MOCK_FAULT_SENTINEL) > _FAULT_MIN_PREFIX * 2:
            ok("the failure sentinel is long enough that a clipped cause cannot pass as drawn")
        else:
            bad(f"the sentinel ({len(MOCK_FAULT_SENTINEL)} chars) must exceed twice the probe "
                f"({_FAULT_MIN_PREFIX}), or the truncation arm cannot fire")
        # ── #295/U5: no header text fused into a rule ─────────────────────────────────────────
        # The POSITIVE shape is the one the committed grid draws: the header, a BLANK gap, then the
        # composer rule. `_RULE_CHAR` is repeated rather than pasted so the arm reads as a shape.
        rule = _RULE_CHAR * 40
        u5_ok = [
            "jack \u00b7 m \u00b7 /x \u00b7 main",
            "",
            "  you \u25b8 hello world",
            "",
            rule,
            "\u276f ",
            rule,
        ]
        try:
            rc, why = check_header_not_fused(u5_ok)
            if rc:
                ok("the header rule ACCEPTS a header separated from the rules by a blank gap")
            else:
                bad(f"a header above a blank gap must pass the rule: {why}")
        except NameError:
            bad("check_header_not_fused is not defined")
        # Each negative arm isolates ONE of the three shapes U5 is about, so a rule that checked only
        # the fused row would be caught by the adjacent-rule arm, and vice versa.
        for name, rows in (
            # The shipped defect, verbatim: the transcript's top border carried the title.
            ("a title fused into the rule", [
                "jack\u2500\u2500\u2500\u2500\u2500\u2500\u2500\u2500", "", "\u276f ", rule]),
            # The same defect seen from the rule's side: the rule spans around the title.
            ("a rule carrying the header text", [
                "jack \u00b7 m \u00b7 /x",
                _RULE_CHAR * 10 + " " + "jack \u00b7 m \u00b7 /x" + " " + _RULE_CHAR * 10,
                "\u276f "]),
            # The gap closed: the border sits directly beneath the header, no blank row between.
            ("a rule directly beneath the header", [
                "jack \u00b7 m \u00b7 /x", rule, "\u276f "]),
            ("no header at all", [rule, "\u276f ", rule]),
        ):
            try:
                if not check_header_not_fused(rows)[0]:
                    ok(f"the header rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_header_not_fused is not defined")
        # A single U+2500 inside ordinary prose is NOT a rule; the arm exists because a rule that
        # keyed on the glyph alone would reject the composer row and any prose containing a dash.
        prose = ["jack \u00b7 m \u00b7 /x", "  a reason \u2500 not a border", "\u276f "]
        try:
            if check_header_not_fused(prose)[0]:
                ok("the header rule ignores a stray rule glyph in prose")
            else:
                bad("a lone U+2500 in prose must not read as a fused rule")
        except NameError:
            bad("check_header_not_fused is not defined")
        # ── #295/U8: one answer row per logical line, each under the gutter ───────────────────
        # The POSITIVE shape is the committed grid's: a `[jack]` speaker row, then one gutter row
        # per sentinel. `MOCK_REPLY_LINES` is read for the sentinels rather than pasted, exactly as
        # the CI witness does, so the arm cannot drift from the text the mock serves.
        nl_sentinels = [ln.strip().rstrip(".").strip()
                        for ln in MOCK_REPLY_LINES.split("\n") if ln.strip()]
        u8_ok = (
            ["", _SPEAKER_JACK + " 00:00:00Z"]
            + [_ANSWER_GUTTER + tok + "." for tok in nl_sentinels]
            + ["", "\u276f "]
        )
        try:
            rc, why = check_answer_newline_indent(u8_ok, nl_sentinels)
            if rc:
                ok("the newline rule ACCEPTS one gutter row per logical line")
            else:
                bad(f"a correctly indented newline answer must pass the rule: {why}")
        except NameError:
            bad("check_answer_newline_indent is not defined")
        # Each negative arm isolates ONE shape, so a rule that only counted rows, or only looked
        # for the gutter, is caught by the arm it ignores. The merged-row arm is the one that
        # matters most: dropping the message's newlines is a DIFFERENT defect from an unindented
        # continuation, and it must report itself as such rather than as a row count mismatch.
        for name, rows in (
            ("every line merged onto one gutter row",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + " ".join(t + "." for t in nl_sentinels), "", "\u276f "]),
            ("a continuation flushed to column 0",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + nl_sentinels[0] + ".",
              nl_sentinels[1] + ".", "", "\u276f "]),
            ("no answer block at all",
             ["", _SPEAKER_JACK + " 00:00:00Z", "", "\u276f "]),
        ):
            try:
                if not check_answer_newline_indent(rows, nl_sentinels)[0]:
                    ok(f"the newline rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_answer_newline_indent is not defined")
        # The merged-row arm must be DISTINGUISHABLE from a row-count mismatch: the two send a
        # reader to different places (renderer dropped newlines vs. a row per line went missing).
        try:
            _, merged_why = check_answer_newline_indent(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + " ".join(t + "." for t in nl_sentinels), "", "\u276f "],
                nl_sentinels)
            _, flush_why = check_answer_newline_indent(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + nl_sentinels[0] + ".",
                 nl_sentinels[1] + ".", "", "\u276f "],
                nl_sentinels)
            if "dropped the message's interior newlines" in merged_why \
                    and "dropped the message's interior newlines" not in flush_why:
                ok("the newline rule tells a dropped newline from a flush-left continuation")
            else:
                bad(f"merged-row and flush-left reasons must differ: {merged_why!r} vs "
                    f"{flush_why!r}")
        except NameError:
            bad("check_answer_newline_indent is not defined")
        try:
            rc, why = check_answer_newline_indent(u8_ok, ["ONLYLINE"])
            if not rc:
                ok("the newline rule refuses a one-line reply (it cannot witness an indent)")
            else:
                bad("a one-line reply must not pass a newline-indent rule")
        except NameError:
            bad("check_answer_newline_indent is not defined")
        # ── #295/U8: a MARKDOWN answer took the general path, not the fast one ────────────────
        # The value of this rule is that it can tell the two paths apart from a MONOCHROME grid, so
        # the accept arm is the styled frame and each defect is rejected on its own.
        md_ok = (
            ["", _SPEAKER_JACK + " 00:00:00Z"]
            + [_ANSWER_GUTTER + MOCK_REPLY.split("\n")[0]]
            + [_ANSWER_GUTTER + MOCK_MARK_HEADING]
            + [_ANSWER_GUTTER + MOCK_MARK_BULLET_GLYPH + " " + MOCK_MARK_BULLET]
            + ["", "\u276f "]
        )
        try:
            rc, why = check_markdown_answer(md_ok)
            if rc:
                ok("the markdown rule ACCEPTS a stripped heading and a bulleted item")
            else:
                bad(f"a correctly styled markdown answer must pass the rule: {why}")
        except NameError:
            bad("check_markdown_answer is not defined")
        # Each negative arm isolates ONE defect. The two marker-verbatim arms are the ones that
        # matter: they are the fast path having drawn a marker as prose, which is the exact failure
        # this whole scenario exists to catch, and each names its own marker.
        for name, rows in (
            ("a heading marker drawn verbatim",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "## " + MOCK_MARK_HEADING,
              _ANSWER_GUTTER + MOCK_MARK_BULLET_GLYPH + " " + MOCK_MARK_BULLET, "", "\u276f "]),
            ("a list marker drawn verbatim",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_MARK_HEADING,
              _ANSWER_GUTTER + "- " + MOCK_MARK_BULLET, "", "\u276f "]),
            ("no answer block at all",
             ["", _SPEAKER_JACK + " 00:00:00Z", "", "\u276f "]),
            ("the heading text never drawn",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_MARK_BULLET_GLYPH + " " + MOCK_MARK_BULLET, "", "\u276f "]),
            ("the list-item text never drawn",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_MARK_HEADING, "", "\u276f "]),
        ):
            try:
                if not check_markdown_answer(rows)[0]:
                    ok(f"the markdown rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_markdown_answer is not defined")
        # The two marker-verbatim arms must be DISTINGUISHABLE from each other and from a missing
        # text arm: they send a reader to different places (the heading lexer vs. the list lexer).
        try:
            _, head_why = check_markdown_answer(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + "## " + MOCK_MARK_HEADING,
                 _ANSWER_GUTTER + MOCK_MARK_BULLET_GLYPH + " " + MOCK_MARK_BULLET, "", "\u276f "])
            _, list_why = check_markdown_answer(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + MOCK_MARK_HEADING,
                 _ANSWER_GUTTER + "- " + MOCK_MARK_BULLET, "", "\u276f "])
            if "heading's `##` marker" in head_why and "list item's `- ` marker" in list_why:
                ok("the markdown rule names WHICH marker was drawn verbatim")
            else:
                bad(f"heading and list marker reasons must differ: {head_why!r} vs {list_why!r}")
        except NameError:
            bad("check_markdown_answer is not defined")
        # ── #295/U8: a FENCED-CODE answer. The fence is the remaining marker whose transformation
        # survives into a monochrome grid, and it is a different KIND of evidence from the heading
        # and the list item: those rewrite a marker and keep the text in place, while a fence drops
        # both markers and INDENTS the body (`CODE_INDENT`, tui.rs:102). So the accept arm is an
        # indented body with no marker visible, and each defect is rejected on its own.
        indent = MOCK_CODE_INDENT
        fence_ok = (
            ["", _SPEAKER_JACK + " 00:00:00Z"]
            + [_ANSWER_GUTTER + "PARITYOK."]
            + [_ANSWER_GUTTER + indent + MOCK_FENCE_BODY]
            + ["", "\u276f "]
        )
        try:
            rc, why = check_fence_answer(fence_ok)
            if rc:
                ok("the fence rule ACCEPTS a body indented under a dropped marker")
            else:
                bad(f"a correctly rendered fenced block must pass the rule: {why}")
        except NameError:
            bad("check_fence_answer is not defined")
        # Each negative arm isolates ONE defect. The unindented arm is the one that matters most: it
        # is the plain-text fast path having drawn the fence as three prose lines.
        for name, rows in (
            ("a body drawn at the ordinary answer column",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "PARITYOK.",
              _ANSWER_GUTTER + MOCK_FENCE_BODY, "", "\u276f "]),
            ("a fence marker leaked into the render",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "PARITYOK.",
              _ANSWER_GUTTER + MOCK_FENCE_MARKER,
              _ANSWER_GUTTER + indent + MOCK_FENCE_BODY, "", "\u276f "]),
            ("the fence body never drawn",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "PARITYOK.", "", "\u276f "]),
            ("an over-indented body",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "PARITYOK.",
              _ANSWER_GUTTER + indent + indent + MOCK_FENCE_BODY, "", "\u276f "]),
            ("no answer block at all",
             ["", _SPEAKER_JACK + " 00:00:00Z", "", "\u276f "]),
        ):
            try:
                if not check_fence_answer(rows)[0]:
                    ok(f"the fence rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_fence_answer is not defined")
        # The two column defects must be DISTINGUISHABLE from each other: they send a reader to
        # different places (the lexer vs. the indent constant), and a shared reason would hide which.
        try:
            _, flat_why = check_fence_answer(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + "PARITYOK.",
                 _ANSWER_GUTTER + MOCK_FENCE_BODY, "", "\u276f "])
            _, deep_why = check_fence_answer(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + "PARITYOK.",
                 _ANSWER_GUTTER + indent + indent + MOCK_FENCE_BODY, "", "\u276f "])
            if "fast path drawing the fence as prose" in flat_why and "wrong amount" in deep_why:
                ok("the fence rule distinguishes an unindented body from an over-indented one")
            else:
                bad(f"flat and deep fence reasons must differ: {flat_why!r} vs {deep_why!r}")
        except NameError:
            bad("check_fence_answer is not defined")
        # The scenario arms below are the measured precondition for the whole rule: the body really
        # occurs in the served text, the served text really is a fence, and the reply really trips
        # the fast-path guard so the general path runs at all.
        try:
            if MOCK_FENCE_BODY in MOCK_REPLY_FENCE and MOCK_REPLY_FENCE.count(MOCK_FENCE_MARKER) >= 2:
                ok("the fenced reply really carries its body between two fence markers")
            else:
                bad(f"the fenced reply is malformed: {MOCK_REPLY_FENCE!r}")
            if "\n" in MOCK_REPLY_FENCE and all(
                    len(ln) < MOCK_REPLY_LINE_MAX for ln in MOCK_REPLY_FENCE.split("\n")):
                ok("no line of the fenced reply reaches MOCK_REPLY_LINE_MAX, so the fold cannot make its rows")
            else:
                bad(f"a line of the fenced reply reaches MOCK_REPLY_LINE_MAX: {MOCK_REPLY_FENCE!r}")
            if MOCK_REPLY_FENCE.startswith("PARITYOK"):
                ok("the fenced reply leads with the submit settle token, so the capture settles")
            else:
                bad(f"the fenced reply does not lead with PARITYOK: {MOCK_REPLY_FENCE!r}")
            if _has_markdown_marker(MOCK_REPLY_FENCE):
                ok("the fenced reply trips the fast-path guard, so the GENERAL path really runs")
            else:
                bad("the fenced reply is marker-free, so this capture would prove nothing about styling")
            # A plain fence is deliberate: a language-named one is syntax-highlighted (grey to a pty
            # grid), and a body carrying its own marker would also exercise inline suppression --
            # a distinct claim this scenario must not absorb. Read the marker lines the way the
            # renderer does: everything after the backticks, whitespace-separated, is the language.
            opener = [ln for ln in MOCK_REPLY_FENCE.split("\n") if ln.strip().startswith(MOCK_FENCE_MARKER)]
            lang = (opener[0].strip().lstrip("`").split() or [""])[0] if opener else ""
            if opener and not lang:
                ok("the fenced reply names NO language, so no highlighting claim is implied")
            else:
                bad(f"the fenced reply names a language, which a pty grid cannot witness: {MOCK_REPLY_FENCE!r}")
            if not any(ln.lstrip().startswith(("#", "- ", "> ", "|"))
                       for ln in MOCK_REPLY_FENCE.split("\n")[1:-1]):
                ok("the fence body carries no markdown marker of its own")
            else:
                bad(f"the fence body carries a marker, which would fold inline suppression in: {MOCK_REPLY_FENCE!r}")
        except NameError:
            bad("_has_markdown_marker or fence_language_for is not defined")
        # The #295/U8 BLOCK-QUOTE rule. The accept arm is the one shape that matters: the gutter
        # followed IMMEDIATELY by the lead-in, since that doubling is the whole claim. The negative
        # arms are each a distinct defect, and the third one is the reason this scenario exists —
        # a lead-in drawn on EVERY row would still satisfy a naive "the quoted row has a `│ ` before
        # it" reading, so the rule must reject it on the specificity arm alone.
        quote_ok = (
            ["", _SPEAKER_JACK + " 00:00:00Z"]
            + [_ANSWER_GUTTER + "PARITYOK."]
            + [_ANSWER_GUTTER + MOCK_QUOTE_LEADIN + MOCK_QUOTE_BODY]
            + ["", "\u276f "]
        )
        try:
            rc, why = check_quote_answer(quote_ok)
            if rc:
                ok("the quote rule ACCEPTS a lead-in glyph in place of a stripped marker")
            else:
                bad(f"a correctly rendered block quote must pass the rule: {why}")
        except NameError:
            bad("check_quote_answer is not defined")
        for name, rows in (
            ("a marker drawn as prose",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "PARITYOK.",
              _ANSWER_GUTTER + "> " + MOCK_QUOTE_BODY, "", "\u276f "]),
            ("a quote whose lead-in was never synthesised",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "PARITYOK.",
              _ANSWER_GUTTER + MOCK_QUOTE_BODY, "", "\u276f "]),
            ("a lead-in drawn unconditionally",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_QUOTE_LEADIN + "PARITYOK.",
              _ANSWER_GUTTER + MOCK_QUOTE_LEADIN + MOCK_QUOTE_BODY, "", "\u276f "]),
            ("the quoted line never drawn",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + "PARITYOK.", "", "\u276f "]),
            ("no answer block at all",
             ["", _SPEAKER_JACK + " 00:00:00Z", "", "\u276f "]),
        ):
            try:
                if not check_quote_answer(rows)[0]:
                    ok(f"the quote rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_quote_answer is not defined")
        # The lead-in must be SPECIFIC to the quoted row, and the reason must say so rather than
        # blaming the quoted row — the reader has to know whether to look at the lexer or at a
        # lead-in that is emitted somewhere it does not belong.
        try:
            _, spec_why = check_quote_answer(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + MOCK_QUOTE_LEADIN + "PARITYOK.",
                 _ANSWER_GUTTER + MOCK_QUOTE_LEADIN + MOCK_QUOTE_BODY, "", "\u276f "])
            if "unconditionally" in spec_why:
                ok("the quote rule names an unconditional lead-in as the defect")
            else:
                bad(f"an unconditional lead-in must be named as such: {spec_why!r}")
        except NameError:
            bad("check_quote_answer is not defined")
        # Scenario preconditions: the served text really carries the body, really opens a quote
        # line, and really trips the fast-path guard so the GENERAL path runs at all.
        try:
            if MOCK_QUOTE_BODY in MOCK_REPLY_QUOTE:
                ok("the quoted reply really carries its body token")
            else:
                bad(f"the quoted reply is malformed: {MOCK_REPLY_QUOTE!r}")
            if any(ln.lstrip().startswith("> ") for ln in MOCK_REPLY_QUOTE.split("\n")):
                ok("the quoted reply really opens a block-quote line, so the lexer sees a marker")
            else:
                bad(f"the quoted reply carries no '> ' line, so no quote is exercised: {MOCK_REPLY_QUOTE!r}")
            if MOCK_REPLY_QUOTE.startswith("PARITYOK"):
                ok("the quoted reply leads with the submit settle token, so the capture settles")
            else:
                bad(f"the quoted reply does not lead with PARITYOK: {MOCK_REPLY_QUOTE!r}")
            if _has_markdown_marker(MOCK_REPLY_QUOTE):
                ok("the quoted reply trips the fast-path guard, so the GENERAL path really runs")
            else:
                bad("the quoted reply is marker-free, so this capture would prove nothing about styling")
            if "\n" in MOCK_REPLY_QUOTE and all(
                    len(ln) < MOCK_REPLY_LINE_MAX for ln in MOCK_REPLY_QUOTE.split("\n")):
                ok("no line of the quoted reply reaches MOCK_REPLY_LINE_MAX, so the fold cannot make its rows")
            else:
                bad(f"a line of the quoted reply reaches MOCK_REPLY_LINE_MAX: {MOCK_REPLY_QUOTE!r}")
            # The lead-in is byte-for-byte the answer gutter. Assert that EQUALITY as a measured
            # precondition: it is why a column offset cannot witness this scenario, and if either
            # glyph ever changes the rule's reasoning must be revisited rather than silently kept.
            if MOCK_QUOTE_LEADIN == _ANSWER_GUTTER:
                ok("the quote lead-in is exactly the answer gutter, so no column offset can witness it")
            else:
                bad(f"the lead-in {MOCK_QUOTE_LEADIN!r} no longer equals the gutter {_ANSWER_GUTTER!r}: "
                    "a column comparison would now be unambiguous and this rule's rationale is stale")
        except NameError:
            bad("_has_markdown_marker is not defined")
        # ── #295/U8: a PARAGRAPH BREAK drawn as a bar with no text after it ─────────────────
        # The third answer row shape, and the one the U8 provenance rows record as still
        # uncovered: a text row is a gutter plus text, a fence body is a gutter plus an indent,
        # and a break is a gutter plus NOTHING. Its value is entirely in the NEGATIVE arms -- a
        # rule that only looked for "a bar somewhere" would pass the very hole in the mark it
        # exists to catch -- so each defect is rejected on its own.
        para_ok = (
            ["", _SPEAKER_JACK + " 00:00:00Z"]
            + [_ANSWER_GUTTER + MOCK_PARA_LEAD]
            + [_ANSWER_GUTTER]
            + [_ANSWER_GUTTER + MOCK_PARA_AFTER]
            + ["", "\u276f "]
        )
        try:
            rc, why = check_paragraph_break(para_ok)
            if rc:
                ok("the paragraph-break rule ACCEPTS a bare bar between the two paragraphs")
            else:
                bad(f"a correctly drawn paragraph break must pass the rule: {why}")
        except NameError:
            bad("check_paragraph_break is not defined")
        # PATH-INDEPENDENT. The same break drawn on the GENERAL path -- a styled heading ahead of
        # the first paragraph, so the frame is one the markdown lexer produced rather than the
        # plain-text fast path -- must pass unchanged. Both paths emit `Line::from("")` for a blank
        # message line, so a rule that only accepted the fast path's frame would red on a correct
        # render the moment the answer carried a marker.
        try:
            rc, why = check_paragraph_break(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + MOCK_MARK_HEADING,
                 _ANSWER_GUTTER + MOCK_PARA_LEAD,
                 _ANSWER_GUTTER,
                 _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "])
            if rc:
                ok("the paragraph-break rule ACCEPTS a GENERAL-path frame (styled heading, bar, prose)")
            else:
                bad(f"the rule must not depend on which render path drew the frame: {why}")
        except NameError:
            bad("check_paragraph_break is not defined")
        # Each negative arm isolates ONE defect and each has its OWN cause, because the fix differs
        # per arm: collapsed means the lexer dropped the blank line, a hole means the gutter was
        # lost, text-on-the-bar means the paragraphs were merged onto it, and an edge bar means the
        # blank landed at the mark's boundary rather than between two paragraphs.
        for name, rows in (
            ("two paragraphs drawn as adjacent rows",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_PARA_LEAD,
              _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "]),
            ("a blank row with no gutter splitting the block",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_PARA_LEAD,
              "",
              _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "]),
            ("text drawn on the break row",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_PARA_LEAD,
              _ANSWER_GUTTER + "NOTE",
              _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "]),
            ("a bare bar at the HEAD of the run",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER,
              _ANSWER_GUTTER + MOCK_PARA_LEAD,
              _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "]),
            ("a bare bar at the TAIL of the run",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_PARA_LEAD,
              _ANSWER_GUTTER + MOCK_PARA_AFTER,
              _ANSWER_GUTTER, "", "\u276f "]),
            ("no answer block at all",
             ["", _SPEAKER_JACK + " 00:00:00Z", "", "\u276f "]),
            ("the after-sentinel never drawn",
             ["", _SPEAKER_JACK + " 00:00:00Z",
              _ANSWER_GUTTER + MOCK_PARA_LEAD, "", "\u276f "]),
        ):
            try:
                if not check_paragraph_break(rows)[0]:
                    ok(f"the paragraph-break rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_paragraph_break is not defined")
        # The hole and the collapsed break are the two the operator is most likely to confuse, so
        # assert the reasons DISAGREE: they send a reader to different places (a lost gutter vs. a
        # dropped blank line), and a rule that reported one for the other would be misleading in
        # exactly the case it exists for.
        try:
            _, hole_why = check_paragraph_break(
                ["", _SPEAKER_JACK + " 00:00:00Z", _ANSWER_GUTTER + MOCK_PARA_LEAD, "",
                 _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "])
            _, collapse_why = check_paragraph_break(
                ["", _SPEAKER_JACK + " 00:00:00Z", _ANSWER_GUTTER + MOCK_PARA_LEAD,
                 _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "])
            if "HOLE" in hole_why and "ADJACENT" in collapse_why:
                ok("the paragraph-break rule tells a HOLE apart from a COLLAPSED break")
            else:
                bad(f"hole and collapse reasons must differ: {hole_why!r} vs {collapse_why!r}")
        except NameError:
            bad("check_paragraph_break is not defined")
        # And the block-drawn-twice case: every committed 160x40 capture draws the answer block
        # TWICE, so the rule must judge the FIRST run and still pass. A whole-file count of bars
        # would red on a correct render -- the same measured lesson as `check_answer_newline_indent`.
        try:
            rc, why = check_paragraph_break(
                ["", _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + MOCK_PARA_LEAD,
                 _ANSWER_GUTTER,
                 _ANSWER_GUTTER + MOCK_PARA_AFTER, "",
                 _SPEAKER_JACK + " 00:00:00Z",
                 _ANSWER_GUTTER + MOCK_PARA_LEAD,
                 _ANSWER_GUTTER,
                 _ANSWER_GUTTER + MOCK_PARA_AFTER, "", "\u276f "])
            if rc:
                ok("the paragraph-break rule judges the FIRST run, so the twice-drawn block still passes")
            else:
                bad(f"a capture that draws the answer block twice must not red on its own render: {why}")
        except NameError:
            bad("check_paragraph_break is not defined")
        # Scenario preconditions for `--mock-reply para`. Each is a property the scenario is
        # WORTHLESS without: a body with no interior blank line witnesses nothing, one that trips
        # the markdown guard lets marker processing explain the bar, one that does not lead with
        # PARITYOK never settles, and one whose lines reach the budget could produce its rows from
        # the fold instead of from the blank line.
        para_lines = MOCK_REPLY_PARA.split("\n")
        try:
            if "" in para_lines[1:-1]:
                ok("the paragraph reply really carries an INTERIOR blank line")
            else:
                bad(f"the paragraph reply has no interior blank line: {MOCK_REPLY_PARA!r}")
            if not _has_markdown_marker(MOCK_REPLY_PARA):
                ok("the paragraph reply stays marker-free, so the bar cannot be marker processing")
            else:
                bad(f"the paragraph reply must be marker-free: {MOCK_REPLY_PARA!r}")
            if MOCK_REPLY_PARA.startswith("PARITYOK"):
                ok("the paragraph reply leads with the submit settle token, so the capture settles")
            else:
                bad(f"the paragraph reply does not lead with PARITYOK: {MOCK_REPLY_PARA!r}")
            over = [ln for ln in para_lines if len(ln) > MOCK_REPLY_LINE_MAX]
            if not over:
                ok("no paragraph-reply line reaches the per-line budget, so no row comes from a fold")
            else:
                bad(f"a paragraph-reply line must stay under {MOCK_REPLY_LINE_MAX} chars so the "
                    f"fold cannot produce its rows: {over!r}")
            if para_lines[1:-1].count("") == 1:
                ok("the paragraph reply carries exactly ONE interior blank, so one bar is expected")
            else:
                bad(f"the paragraph reply must carry exactly one interior blank line: {MOCK_REPLY_PARA!r}")
            if MOCK_PARA_LEAD in MOCK_REPLY_PARA and MOCK_PARA_AFTER in MOCK_REPLY_PARA:
                ok("the paragraph reply carries both sentinels the rule reads")
            else:
                bad(f"the paragraph reply must carry {MOCK_PARA_LEAD!r} and {MOCK_PARA_AFTER!r}: "
                    f"{MOCK_REPLY_PARA!r}")
            if MOCK_PARA_LEAD in para_lines[0] and MOCK_PARA_AFTER in para_lines[-1]:
                ok("each sentinel sits in its own paragraph, so the break lies between them")
            else:
                bad(f"the sentinels must sit in the FIRST and LAST paragraph: {MOCK_REPLY_PARA!r}")
        except NameError:
            bad("_has_markdown_marker or MOCK_REPLY_LINE_MAX is not defined")
        # ── #584: a folded answer broke at a WORD, not at the column budget ────────────────────
        # The accept arm is a frame folded the way the word-boundary fold produces it: each row the
        # message's own text at its offset, trimmed. Every negative arm is a shape the OLD code
        # produced or a way this capture could look like evidence while being none.
        def _fold_words(text, budget):
            """The word fold, mirrored here so the accept arm is independent of the product."""
            rows, rest = [], " ".join(text.split())
            while len(rest) > budget:
                cut = rest.rfind(" ", 0, budget)
                if cut <= 0:
                    cut = budget
                rows.append(rest[:cut].rstrip())
                rest = rest[cut:].lstrip()
            rows.append(rest)
            return rows

        def _fold_midword(text, budget):
            """The defect: cut at exactly `budget`, wherever that lands."""
            flat = " ".join(text.split())
            return [flat[i:i + budget] for i in range(0, len(flat), budget)]

        def _words_frame(rows):
            return (["", _SPEAKER_JACK + " 00:00:00Z"]
                    + [_ANSWER_GUTTER + r for r in rows]
                    + ["", "\u276f "])

        try:
            word_rows = _fold_words(MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_WIDE)
            rc, why = check_word_wrap(_words_frame(word_rows))
            if rc:
                ok("the word-wrap rule ACCEPTS a fold that breaks at word boundaries")
            else:
                bad(f"a word-boundary fold must pass the rule: {why}")
            # BOTH budgets: the same message at the narrow budget is the 80-column capture, and a
            # rule that only understood `ROW_WRAP` would be silent at 78.
            narrow_rows = _fold_words(MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_NARROW)
            rc, why = check_word_wrap(_words_frame(narrow_rows),
                                      text=MOCK_REPLY_WORDS,
                                      budget=MOCK_WORD_BUDGET_NARROW)
            if rc:
                ok(f"the word-wrap rule ACCEPTS the same fold at the {MOCK_WORD_BUDGET_NARROW}-char budget")
            else:
                bad(f"a word-boundary fold must pass at the narrow budget too: {why}")
        except NameError:
            bad("check_word_wrap or MOCK_REPLY_WORDS is not defined")
        # The defect arms: a mid-word cut at EACH budget. This is the reported bug, and it is
        # rejected on its own so a rule that accepted "some rows" cannot pass it.
        for name, budget in (("at the wide budget", MOCK_WORD_BUDGET_WIDE),
                             ("at the narrow budget", MOCK_WORD_BUDGET_NARROW)):
            try:
                mid_rows = _fold_midword(MOCK_REPLY_WORDS, budget)
                rc, why = check_word_wrap(_words_frame(mid_rows), text=MOCK_REPLY_WORDS,
                                          budget=budget)
                if not rc:
                    ok(f"the word-wrap rule rejects a MID-WORD fold {name} on its own")
                else:
                    bad(f"a mid-word fold {name} must be rejected, not passed")
            except NameError:
                bad("check_word_wrap or MOCK_REPLY_WORDS is not defined")
        # And it must say WHICH row split, or the report sends a reader to the wrong place.
        try:
            _, mid_why = check_word_wrap(
                _words_frame(_fold_midword(MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_WIDE)))
            _, one_why = check_word_wrap(_words_frame([MOCK_REPLY_WORDS]))
            if "MID-WORD" in mid_why and "cannot have folded" in one_why:
                ok("the word-wrap rule tells a MID-WORD join apart from an UNFOLDED answer")
            else:
                bad(f"mid-word and unfolded reasons must differ: {mid_why!r} vs {one_why!r}")
        except NameError:
            bad("check_word_wrap is not defined")
        # Captures that look like evidence and are not: an unfolded answer, no block, and a row
        # past the budget. The unfolded arm is the vacuous green this scenario most needs to refuse.
        for name, rows, text, budget in (
            ("an answer that never folded",
             [MOCK_REPLY_WORDS], MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_WIDE),
            ("no answer block at all", [], MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_WIDE),
            ("a row past the budget",
             ["PARITYOK. " + "X" * 120, "tail"], MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_WIDE),
            ("a message not opening with the settle token",
             _fold_words("NOPE " + MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_WIDE),
             "NOPE " + MOCK_REPLY_WORDS, MOCK_WORD_BUDGET_WIDE),
        ):
            try:
                frame = _words_frame(rows) if rows else ["", _SPEAKER_JACK + " 00:00:00Z", "", "\u276f "]
                if not check_word_wrap(frame, text=text, budget=budget)[0]:
                    ok(f"the word-wrap rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_word_wrap is not defined")
        # DEGENERACY GUARD. The scenario is worth nothing unless a fixed cut would have LANDED
        # INSIDE A TOKEN at each budget: if every cut happened to fall on a space, the old defect
        # would have produced a grid this rule accepts, and the capture would green with nothing
        # behind it. Asserted here, not measured from the product, so it fails loudly if the mock
        # text is ever edited.
        try:
            for budget in (MOCK_WORD_BUDGET_WIDE, MOCK_WORD_BUDGET_NARROW):
                hits = _words_midword_cuts(MOCK_REPLY_WORDS, budget)
                if hits:
                    ok(f"#584 scenario discriminates at {budget}: a fixed cut lands mid-word at "
                       f"offset(s) {hits[:4]}")
                else:
                    bad(f"#584 scenario is DEGENERATE at budget {budget}: a fixed cut would land on "
                        f"a space every time, so the old defect would pass this rule")
        except NameError:
            bad("_words_midword_cuts is not defined")
        # Scenario preconditions for `--mock-reply words`, the same shape the paragraph scenario
        # asserts: each is a property the capture is worthless without.
        try:
            if len(MOCK_REPLY_WORDS) > MOCK_WORD_BUDGET_WIDE:
                ok("the words reply runs past the wide budget, so the 160-column chain folds")
            else:
                bad(f"the words reply must exceed {MOCK_WORD_BUDGET_WIDE} chars: "
                    f"{len(MOCK_REPLY_WORDS)}")
            if not _has_markdown_marker(MOCK_REPLY_WORDS):
                ok("the words reply stays marker-free, so the fast path draws it verbatim")
            else:
                bad(f"the words reply must be marker-free: {MOCK_REPLY_WORDS!r}")
            if MOCK_REPLY_WORDS.startswith(MOCK_WORD_LEAD):
                ok("the words reply leads with the submit settle token, so the capture settles")
            else:
                bad(f"the words reply does not lead with {MOCK_WORD_LEAD!r}")
            if "\n" not in MOCK_REPLY_WORDS:
                ok("the words reply carries no interior newline, so every row comes from the FOLD")
            else:
                bad(f"the words reply must be one paragraph: {MOCK_REPLY_WORDS!r}")
            wide = [w for w in MOCK_REPLY_WORDS.split() if len(w) > MOCK_WORD_BUDGET_NARROW]
            if not wide:
                ok("no token exceeds the narrow budget, so no row comes from a hard break")
            else:
                bad(f"the words reply must carry no token wider than {MOCK_WORD_BUDGET_NARROW}: "
                    f"{wide!r}")
        except NameError:
            bad("MOCK_REPLY_WORDS or MOCK_WORD_BUDGET_* is not defined")
        # The #295/U7 task-list rule. Its value is the NEGATIVE arms: the words `task list` alone
        # are satisfied by a grid that shows a title over nothing, or the conversation frame with
        # the keypress ignored, so the accept arm is the measured panel and each defect is rejected
        # on its own.
        u7_ok = (
            ["\u250c" + "task list \u00b7 3 \u00b7 ^T to close" + "\u2500" * 40,
             "\u2502\u2714 TASK_ALPHA_DONE",
             "\u2502\u25fc TASK_BETA_NOW",
             "\u2502\u25fb TASK_GAMMA_NEXT",
             "\u2514" + "\u2500" * 40,
             ""]
        )
        try:
            rc, why = check_task_list(u7_ok)
            if rc:
                ok("the task-list rule ACCEPTS a square panel with one mark per item")
            else:
                bad(f"a correct task panel must pass the rule: {why}")
        except NameError:
            bad("check_task_list is not defined")
        # The accept side must be MEASURED, not derived from the shape this test just invented: the
        # committed capture is main's own U7 render, so a rule that drifted from the renderer reds
        # here instead of only in the CI job that reads the same grid.
        u7_dir = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "fixtures", "tui",
                              "capture-160x40-u7", "004-main-g30f6e27a")
        u7_raw = os.path.join(u7_dir, "key-ctrl-t.raw.txt")
        if not os.path.exists(u7_raw):
            bad(f"#295/U7: no committed panel grid at {u7_raw!r} — the accept arm has no operand")
        else:
            try:
                rows = open(u7_raw, encoding="utf-8").read().splitlines()
                rc, why = check_task_list(rows)
                if rc:
                    ok("the task-list rule accepts the COMMITTED 160x40 panel capture")
                else:
                    bad(f"the committed U7 capture must pass its own rule: {why}")
            except NameError:
                bad("check_task_list is not defined")
        for name, rows in (
            ("no panel at all", [
                "jack \u00b7 model \u00b7 /tmp", "", "you \u25b8 hi", "[jack] 00:00:00Z",
                "\u276f "]),
            ("the composer prompt left on screen", u7_ok + ["\u276f "]),
            ("a stale title count", [
                u7_ok[0].replace("task list \u00b7 3", "task list \u00b7 2")] + u7_ok[1:]),
            ("the three marks collapsed to one", [
                u7_ok[0], "\u2502\u25fb TASK_ALPHA_DONE", "\u2502\u25fb TASK_BETA_NOW",
                "\u2502\u25fb TASK_GAMMA_NEXT", u7_ok[4], ""]),
            ("an item missing from the panel", [
                u7_ok[0], u7_ok[1], u7_ok[3], u7_ok[4], ""]),
            ("a title not on the square border", [
                "\u2500" * 40 + " task list \u00b7 3"] + u7_ok[1:]),
            ("an overlay's rounded corners", [
                "\u256d" + u7_ok[0][1:]] + u7_ok[1:]),
            ("an unclosed panel box", u7_ok[:4] + [""]),
        ):
            try:
                if not check_task_list(rows)[0]:
                    ok(f"the task-list rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_task_list is not defined")
        # "no panel" and "stale count" send a reader to different places (the keypress was ignored
        # vs. the list the model last wrote is not the one on screen), so the reasons must differ.
        try:
            _, absent_why = check_task_list(
                ["jack \u00b7 model \u00b7 /tmp", "", "you \u25b8 hi", ""])
            _, stale_why = check_task_list(
                [u7_ok[0].replace("task list \u00b7 3", "task list \u00b7 2")] + u7_ok[1:])
            if "cannot witness U7" in absent_why and "stale list" in stale_why \
                    and absent_why != stale_why:
                ok("the task-list rule tells an absent panel from a stale one")
            else:
                bad(f"absent-panel and stale-count reasons must differ: {absent_why!r} vs "
                    f"{stale_why!r}")
        except NameError:
            bad("check_task_list is not defined")
        try:
            rc, why = check_task_list(u7_ok, [])
            if not rc:
                ok("the task-list rule refuses an empty checklist (it cannot witness U7)")
            else:
                bad("an empty checklist must not pass a task-list rule")
        except NameError:
            bad("check_task_list is not defined")
        # The #319 speaker-identity rule. Its value is again the NEGATIVE arms: "the words are on
        # screen somewhere" is satisfied by a grid where the typist's turn is a bare echo and Jack's
        # answer is flush-left — precisely the ambiguity #319 removes. The accept arm is MEASURED
        # against the committed U1 capture (main's own render) rather than invented, so a rule that
        # drifted from the renderer reds here instead of only in the CI job reading the same grid.
        s319_ok = [
            "jack \u00b7 model \u00b7 /tmp \u00b7 main \u2731",
            "",
            "\u2500" * 40,
            "operator@jack \u276f think about it first",
            "[jack] 00:00:00Z",
            "\u2502 PARITYOK",
            "",
        ]
        try:
            rc, why = check_speaker_identity(s319_ok)
            if rc:
                ok("#319: the speaker rule ACCEPTS a commanded turn answered behind a gutter")
            else:
                bad(f"a correctly attributed exchange must pass the rule: {why}")
        except NameError:
            bad("check_speaker_identity is not defined")
        s319_dir = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "fixtures",
                                "tui", "capture-160x40-u1", "007-main-ga31ae1e4")
        s319_raw = os.path.join(s319_dir, "submit.raw.txt")
        if not os.path.exists(s319_raw):
            bad(f"#319: no committed exchange grid at {s319_raw!r} — the accept arm has no operand")
        else:
            try:
                rows = open(s319_raw, encoding="utf-8").read().splitlines()
                rc, why = check_speaker_identity(rows)
                if rc:
                    ok("#319: the speaker rule accepts the COMMITTED 160x40 exchange capture")
                else:
                    bad(f"the committed U1 capture must pass its own speaker rule: {why}")
            except NameError:
                bad("check_speaker_identity is not defined")
        for name, rows in (
            ("a bare echo with no prompt wordmark",
             [r for r in s319_ok if "operator@jack" not in r]),
            ("a reply with no speaker header",
             [r for r in s319_ok if not r.startswith("[jack]")]),
            ("a reply flush-left, off the gutter",
             [r.replace("\u2502 PARITYOK", "PARITYOK") for r in s319_ok]),
            ("the retired arrow label",
             [r.replace("[jack] 00:00:00Z", "jack \u25b8 PARITYOK") for r in s319_ok]),
            ("a header ABOVE the turn it answers",
             ["jack \u00b7 model \u00b7 /tmp", "", "[jack] 00:00:00Z",
              "operator@jack \u276f think about it first", "\u2502 PARITYOK", ""]),
            ("the prompt echoed twice",
             s319_ok[:4] + ["operator@jack \u276f think about it first"] + s319_ok[4:]),
        ):
            try:
                if not check_speaker_identity(rows)[0]:
                    ok(f"the speaker rule rejects {name} on its own")
                else:
                    bad(f"{name} must be rejected on its own")
            except NameError:
                bad("check_speaker_identity is not defined")
        # An ABSENT header and a RETIRED one send a reader to different places ("nothing was
        # drawn" vs "the old shape is back"), so the reasons must differ rather than both reading
        # as a missing detail.
        try:
            _, gone_why = check_speaker_identity([r for r in s319_ok if not r.startswith("[jack]")])
            _, old_why = check_speaker_identity(
                [r.replace("[jack] 00:00:00Z", "jack \u25b8 PARITYOK") for r in s319_ok])
            if "no `[jack]" in gone_why and "pre-#319 shape is back" in old_why \
                    and gone_why != old_why:
                ok("#319: the speaker rule tells an absent header from a retired one")
            else:
                bad(f"absent-header and retired-header reasons must differ: {gone_why!r} vs "
                    f"{old_why!r}")
        except NameError:
            bad("check_speaker_identity is not defined")
        # --- #319 slice 3: the HUE half. Fixtures here are the MEASURED palette from a real
        # 120x40 recording of this tree's `jack` (see `check_speaker_colour`), not invented hex.
        s319_col = {
            "1": {"3": [_SPEAKER_USER_FG, _SPEAKER_USER_BG],
                  "4": [_SPEAKER_USER_FG, _SPEAKER_USER_BG]},
            "2": {"3": [_SPEAKER_JACK_FGS[0], "default"]},
            "3": {"0": [_SPEAKER_JACK_FGS[1], "default"]},
        }
        try:
            rc, why = check_speaker_colour(s319_col)
            if rc:
                ok("#319: the colour rule ACCEPTS the measured dark palette (band + both accents)")
            else:
                bad(f"the measured palette must pass the colour rule: {why}")
        except NameError:
            bad("check_speaker_colour is not defined")
        # Each rejection names ONE cause, so a regression points at the layer that broke.
        for name, rows, want in (
            ("a frame with no colour at all (mono, or a pre-sidecar capture)", {}, "no coloured cell"),
            ("the user band dropped", {"1": {"3": [_SPEAKER_USER_FG, "default"]},
                                       "2": {"3": [_SPEAKER_JACK_FGS[0], "default"]}},
             "band background"),
            ("the band drawn without the user accent",
             {"1": {"3": ["b0b0b0", _SPEAKER_USER_BG]},
              "2": {"3": [_SPEAKER_JACK_FGS[0], "default"]}}, "no cell in it uses the user accent"),
            ("no Jack accent",
             {"1": {"3": [_SPEAKER_USER_FG, _SPEAKER_USER_BG]},
              "2": {"3": ["b0b0b0", "default"]}}, "neither Jack accent"),
            ("Jack drawn INSIDE the user's band",
             {"1": {"3": [_SPEAKER_USER_FG, _SPEAKER_USER_BG]},
              "2": {"3": [_SPEAKER_JACK_FGS[0], _SPEAKER_USER_BG]}}, "on the user's band"),
            ("the user accent surviving off the band (the bare-echo composer)",
             {"1": {"3": [_SPEAKER_USER_FG, _SPEAKER_USER_BG]},
              "2": {"3": [_SPEAKER_USER_FG, "default"]},
              "4": {"3": [_SPEAKER_JACK_FGS[0], "default"]}}, "non-band background"),
        ):
            try:
                rc, why = check_speaker_colour(rows)
                if rc:
                    bad(f"the colour rule must reject {name}")
                elif want not in why:
                    bad(f"{name} must be reported as {want!r}, got {why!r}")
                else:
                    ok(f"the colour rule rejects {name} on its own")
            except NameError:
                bad("check_speaker_colour is not defined")
        # VACUITY: the rule must never PASS on a frame that carries no palette. This is the
        # empty-vs-broken trap — a mono render drops the band BY DESIGN (`tui.rs:5738`), so a PASS
        # there would report the hue as witnessed when nothing was ever painted.
        try:
            rc, why = check_speaker_colour({})
            if not rc and "cannot witness the hue" in why:
                ok("#319: an empty palette is UNWITNESSED, never a vacuous colour PASS")
            else:
                bad(f"an empty attribute map must refuse to pass, got {rc} / {why!r}")
        except NameError:
            bad("check_speaker_colour is not defined")
        # --- #319 slice 4: the LIGHT table. The issue says the look must stay readable on dark
        # AND light; before this slice the rule graded dark only. The same measured-shaped fixture
        # with the light values must pass the SAME rule, and the dark fixture must NOT pass under
        # the light table — otherwise `--theme` would be decorative and a light capture would be
        # graded against the dark palette, reporting a correct render as a defect.
        s319_light = {
            "1": {"3": [_SPEAKER_PALETTES["light"]["user_fg"],
                        _SPEAKER_PALETTES["light"]["user_bg"]],
                  "4": [_SPEAKER_PALETTES["light"]["user_fg"],
                        _SPEAKER_PALETTES["light"]["user_bg"]]},
            "2": {"3": [_SPEAKER_PALETTES["light"]["jack_fgs"][0], "default"]},
            "3": {"0": [_SPEAKER_PALETTES["light"]["jack_fgs"][1], "default"]},
        }
        try:
            rc, why = check_speaker_colour(s319_light, "light")
            if rc:
                ok("#319: the colour rule ACCEPTS the light palette (pale band, dark ink)")
            else:
                bad(f"the light palette must pass the colour rule: {why}")
            rc, why = check_speaker_colour(s319_col, "light")
            if rc:
                bad("the DARK fixture must NOT pass under the light table — a theme-blind rule "
                    "would grade a light capture against the wrong palette")
            else:
                ok("#319: the dark palette is REJECTED under the light table (the axis is real)")
            rc, why = check_speaker_colour(s319_light, "dark")
            if rc:
                bad("the LIGHT fixture must NOT pass under the dark table")
            else:
                ok("#319: the light palette is REJECTED under the dark table (neither is silent)")
            rc, why = check_speaker_colour(s319_light, "sepia")
            if not rc and "unknown theme" in why:
                ok("#319: an unknown theme is refused by name, never defaulted to dark")
            else:
                bad(f"an unknown theme must be refused by name, got {rc} / {why!r}")
        except NameError:
            bad("check_speaker_colour is not defined")
        # The sidecar round-trips: what the recorder writes is what the rule reads. Recorded
        # through the real writer, so a change to either side of that seam fails here.
        col_dir = os.path.join(td, "colour")
        record_baseline(col_dir, [("submit", "")], [("submit", "gr\u00edd")], "jack", True,
                        cols=160, rows=40, attr_snaps=[("submit", s319_col)])
        col_file = _attr_step_file(col_dir, "submit")
        if not os.path.exists(col_file):
            bad(f"a capture with attributes must write {os.path.basename(col_file)!r}")
        else:
            back = json.load(open(col_file, encoding="utf-8"))
            if back == s319_col:
                ok("#319: the attribute sidecar round-trips through record_baseline unchanged")
            else:
                bad(f"the attribute sidecar must round-trip: {back!r} != {s319_col!r}")
            # And the rule judges what came back off disk, not just the dict in memory.
            if check_speaker_colour(back)[0]:
                ok("#319: the colour rule accepts the palette re-read from the sidecar")
            else:
                bad("the palette re-read from disk must pass the colour rule")
        # A parity baseline (no `attr_snaps`) must NOT grow an attribute file: that writer path is
        # shared, and a new file there would change the committed baseline's shape silently.
        plain_dir = os.path.join(td, "colour-plain")
        record_baseline(plain_dir, [("submit", "")], [("submit", "gr\u00edd")], "jack", True)
        if os.path.exists(_attr_step_file(plain_dir, "submit")):
            bad("a baseline recorded WITHOUT attributes must not grow an attribute sidecar")
        else:
            ok("#319: a baseline with no attributes writes no attribute sidecar (the shared writer)")
        # The `fold` step: TWO keys, not a control byte, and the argument is refused rather than
        # ignored. `key enter`/`key tab` stay refused (their arms are above, untouched) — this is a
        # separate step kind precisely because `_KEY_RE` must not be widened.
        try:
            got = _fold_bytes("")
            if got == bytes([0x09, 0x0d]):
                ok(f"the `fold` step sends tab-then-enter as {got!r}")
            else:
                bad(f"`fold` must send tab-then-enter, got {got!r}")
        except NameError:
            bad("_fold_bytes is not defined")
        for fold_arg in ("now", "collapse", "enter"):
            try:
                _fold_bytes(fold_arg)
            except SystemExit:
                ok(f"`fold` refuses the argument {fold_arg!r} instead of ignoring it")
            else:
                bad(f"`fold {fold_arg}` must be refused, not silently dropped")
        nl = normalise("\n".join(folded_rows))
        if not any("⎿" in r or "+825 chars" in r for r in nl):
            ok("normalise drops the fold markers (the shape rule must read the raw grid)")
        else:
            bad(f"normalise must not carry the fold markers: {nl}")
        # A sidecar is capture evidence, never a baseline: --diff must ignore it on EITHER side, and
        # must not require it (an older capture, recorded before the sidecar existed, still diffs).
        os.remove(_raw_step_file(after_dir, "type hello world"))
        with open(os.path.join(before_dir, "extra.raw.txt"), "w") as f:
            f.write("a sidecar that is not named by the manifest\n")
        _, results = compare_captures(before_dir, after_dir)
        if all(not d for _, _, d in results):
            ok("--diff ignores .raw.txt in both directions: neither writes nor requires it")
        else:
            bad(f"a raw sidecar must not enter the diff: {results}")
        record_baseline(after_dir, st, before, "jack", True, cols=160, rows=40)
        planted = [("paint", "❯\n? for shortcuts"),
                   ("type hello world", "❯ hello worLd")]
        record_baseline(after_dir, st, planted, "jack", True, cols=160, rows=40)
        _, results = compare_captures(before_dir, after_dir)
        hit = [(label, d) for label, _, d in results if d]
        if len(hit) == 1 and hit[0][0] == "type hello world" and hit[0][1][0][0] == 0:
            ok("a planted one-character change names the step and row that moved")
        else:
            bad(f"the capture diff must name 'type hello world' row 0: {hit}")
        record_baseline(after_dir, st, before, "jack", True, cols=120, rows=40)
        try:
            compare_captures(before_dir, after_dir)
            bad("a window mismatch must not compare")
        except SystemExit as e:
            if e.code == 2:
                ok("a window mismatch is exit 2, never a PASS")
            else:
                bad(f"a window mismatch must exit 2 for the CI wrapper, got {e.code}")
        # #319 slice 4: the PALETTE axis. A dark capture and a light one differ in every coloured
        # cell, so pairing them would report the palette as a layout defect. Exit 2, like the other
        # scenario axes — and the ABSENT key means dark, so a capture from before this axis existed
        # still pairs with an explicitly-dark one instead of being refused.
        record_baseline(after_dir, st, before, "jack", True, cols=160, rows=40)
        bm = json.load(open(os.path.join(before_dir, "manifest.json"), encoding="utf-8"))
        if "theme" not in bm:
            ok("#319: a capture with no --theme records no theme key (absence means dark)")
        else:
            bad(f"an unthemed capture must not grow a theme key: {bm.get('theme')!r}")
        if all(not d for _, _, d in compare_captures(before_dir, after_dir)[1]):
            ok("#319: an unthemed capture still diff-pairs (absence is dark, not a mismatch)")
        else:
            bad("an unthemed capture must still pair with an unthemed one")
        # The pair that actually exercises the contract: UNTHEMED before vs EXPLICIT dark after.
        # Comparing raw `.get("theme")` would see `None` vs `"dark"` and refuse a legitimate pair;
        # the normalisation is what makes "absence means dark" true rather than merely written down.
        record_baseline(after_dir, st, before, "jack", True, cols=160, rows=40, theme="dark")
        try:
            if all(not d for _, _, d in compare_captures(before_dir, after_dir)[1]):
                ok("#319: an unthemed capture pairs with an explicitly-DARK one (absent means dark)")
            else:
                bad("an unthemed capture must pair with an explicit dark one")
        except SystemExit as e:
            bad(f"unthemed vs explicit-dark must pair, not refuse (exit {e.code}): "
                "absence is normalised to dark")
        record_baseline(after_dir, st, before, "jack", True, cols=160, rows=40, theme="light")
        try:
            compare_captures(before_dir, after_dir)
            bad("a theme mismatch must not compare")
        except SystemExit as e:
            if e.code == 2:
                ok("#319: a theme mismatch is exit 2, never a PASS (a palette is not layout)")
            else:
                bad(f"a theme mismatch must exit 2 for the CI wrapper, got {e.code}")
        lm = json.load(open(os.path.join(after_dir, "manifest.json"), encoding="utf-8"))
        if lm.get("theme") == "light":
            ok("#319: the theme lands in the capture manifest as a named table")
        else:
            bad(f"a themed capture must record its theme: {lm.get('theme')!r}")

    # The U6 tool-result scenario: a DIFFERENT SSE shape (a `tool_use` block), a fixture that is
    # one LONG line, and a capture comparison that refuses to pair it with a text-only capture
    # even when the script labels are identical.
    if b"tool_use" in _sse_tool_body("t1", "Read", "{}") and \
            b"tool_use" not in _sse_body(MOCK_REPLY):
        ok("the tool-result turn emits a tool_use block; the text turn never does")
    else:
        bad("the tool-result turn must emit a tool_use block the text turn does not")
    if len(MOCK_TOOL_CONTENT.strip()) > 512 and "\n" not in MOCK_TOOL_CONTENT.strip():
        ok("the tool-result fixture is ONE long line (the U6 fold shape)")
    else:
        bad(f"the tool-result fixture must be one long line: {MOCK_TOOL_CONTENT[:80]!r}…")
    with tempfile.TemporaryDirectory() as td:
        tool_dir = os.path.join(td, "tool")
        text_dir = os.path.join(td, "text")
        st = [("paint", ""), ("type hello world", "")]
        grids = [("paint", "❯\n? for shortcuts"), ("type hello world", "❯ hello world")]
        record_baseline(tool_dir, st, grids, "jack", True, cols=160, rows=40,
                        mock_tool="Read")
        record_baseline(text_dir, st, grids, "jack", True, cols=160, rows=40)
        try:
            compare_captures(tool_dir, text_dir)
            bad("a mock-tool mismatch must not compare")
        except SystemExit as e:
            if e.code == 2:
                ok("a mock-tool mismatch is exit 2, never a PASS")
            else:
                bad(f"a mock-tool mismatch must exit 2 for the CI wrapper, got {e.code}")

    # The #295/U7 axis: a `TodoWrite` turn is a DIFFERENT scenario from the `Read` one, and the
    # capture comparison must refuse to pair them for the same reason it refuses tool-vs-text.
    # Both checks are on structure, never on a rendered grid, so neither needs a drive.
    if b"tool_use" in _sse_tool_body("t2", MOCK_TASK_TOOL_NAME, MOCK_TASK_INPUT):
        ok(f"the task-list turn emits a tool_use block for {MOCK_TASK_TOOL_NAME}")
    else:
        bad(f"the {MOCK_TASK_TOOL_NAME} turn must emit a tool_use block")
    # Every accepted `--mock-tool` name must be DIFFERENT from every other, or two scenarios would
    # share one manifest value and `--diff` could not tell their captures apart.
    if len(set(MOCK_TOOL_NAMES)) == len(MOCK_TOOL_NAMES):
        ok("every accepted --mock-tool name is distinct")
    else:
        bad(f"the accepted --mock-tool names collide: {MOCK_TOOL_NAMES!r}")
    # The checklist must carry all THREE statuses the panel distinguishes. Two would let a capture
    # pass while the third mark (the pending `◻`, the one the default arm draws) was never drawn.
    marks = {item["status"] for item in MOCK_TASK_ITEMS}
    if marks == {"completed", "in_progress", "pending"}:
        ok("the task-list turn carries all three statuses the panel draws differently")
    else:
        bad(f"the task-list turn must carry completed/in_progress/pending, got {sorted(marks)!r}")
    # Every item needs a non-empty activeForm: the tool's schema REQUIRES it, so a mock call
    # missing one would be rejected by the product's own validation and the panel would stay empty
    # while the capture still recorded a "tool turn" — a green that witnessed nothing.
    if all(item.get("activeForm") for item in MOCK_TASK_ITEMS):
        ok("every mocked todo carries the activeForm the tool schema requires")
    else:
        bad(f"a mocked todo is missing activeForm: {MOCK_TASK_ITEMS!r}")
    with tempfile.TemporaryDirectory() as td:
        task_dir = os.path.join(td, "task")
        read_dir = os.path.join(td, "read")
        st = [("paint", ""), ("key ctrl-t", "")]
        grids = [("paint", "❯"), ("key ctrl-t", "task list · 3")]
        record_baseline(task_dir, st, grids, "jack", True, cols=160, rows=40,
                        mock_tool=MOCK_TASK_TOOL_NAME)
        record_baseline(read_dir, st, grids, "jack", True, cols=160, rows=40,
                        mock_tool=MOCK_TOOL_NAME)
        try:
            compare_captures(task_dir, read_dir)
            bad("a TodoWrite-vs-Read capture pair must not compare")
        except SystemExit as e:
            if e.code == 2:
                ok("a task-list capture never pairs with a tool-result capture (exit 2)")
            else:
                bad(f"a task-vs-read mismatch must exit 2, got {e.code}")

    # A BOOLEAN flag must advance by ONE, not by the loop's usual two. `--no-mock` used to swallow
    # the flag after it — `--no-mock --mock-tool Read` ate "Read" and then rejected a token that was
    # never on the command line (`unknown option 'Read'`), a usage error naming the wrong argument
    # from a line that was correct. It survived because the flag in LAST position happened to work,
    # which is the only order the CI jobs and the docs used. Asserted on the MESSAGE, not the exit
    # code: `sys.exit(<str>)` raises SystemExit with the string as `.code` and prints nothing while
    # the exception is caught, so a stderr read sees "" and a code-only check passes either way.
    for after in (["--mock-tool", MOCK_TOOL_NAME], ["--mock-reply", MOCK_REPLY_LONG_NAME]):
        code = None
        try:
            main(["--record", os.path.join(tempfile.gettempdir(), "no-mock-parse"),
                  "--jack", "x", "--script", "y", "--no-mock"] + after)
        except SystemExit as e:
            code = e.code
        got = "" if code is None else str(code)
        if "unknown option" in got:
            bad(f"--no-mock swallows the flag after it: {after!r} -> {got.strip()!r}")
            break
        if "conflicts with --no-mock" not in got:
            bad(f"--no-mock must reach the conflict check, not some other exit: {got.strip()!r}")
            break
    else:
        ok("--no-mock advances by one, so it never swallows the flag that follows it")

    # #295/U3: the FAULT axis excludes the other content axes. A refused call streams no reply,
    # no reasoning and no tool call, so each of these pairs describes a scenario that cannot
    # happen — and `record_baseline` writes EVERY axis into the manifest, so allowing the pair
    # would record a capture claiming content the grid cannot show, which `--diff` would then
    # refuse to pair for a reason the operator never chose. Asserted on the MESSAGE, not the exit
    # code, for the reason spelled out above the `--no-mock` arm: `sys.exit(<str>)` puts the text
    # in `.code`, so a code-only check cannot tell which refusal fired.
    for extra, expect in (
        (["--mock-reply", MOCK_REPLY_LONG_NAME], "combine with --mock-reply"),
        (["--mock-thinking"], "combine with --mock-thinking"),
        (["--mock-tool", MOCK_TOOL_NAME], "combine with --mock-tool"),
    ):
        code = None
        try:
            main(["--record", os.path.join(tempfile.gettempdir(), "fault-combo"),
                  "--jack", "x", "--script", "y", "--mock-fault"] + extra)
        except SystemExit as e:
            code = e.code
        got = "" if code is None else str(code)
        if expect not in got:
            bad(f"--mock-fault must refuse {extra[0]} explicitly, got: {got.strip()!r}")
            break
    else:
        ok("--mock-fault names the content axis it refuses (reply, reasoning, tool)")
    # The negative half: a LONE fault axis must not be refused as a combination, or the three arms
    # above would pass on a guard that refuses every invocation. `--no-mock` supplies the witness,
    # and it must be the FIRST thing to refuse: the gateway check runs before the pair checks, so
    # seeing the gateway conflict proves no pair guard fired. Stated this way the arm never reaches
    # the pyte re-exec — a call without `--no-mock` would fall through the guards, pass
    # `parse_script`, and re-exec the interpreter mid-self-test, which is what this replaced.
    code = None
    try:
        main(["--record", os.path.join(tempfile.gettempdir(), "fault-alone"),
              "--jack", "x", "--script", "y", "--mock-fault", "--no-mock"])
    except SystemExit as e:
        code = e.code
    got = "" if code is None else str(code)
    if "combine with" in got:
        bad(f"--mock-fault alone was refused as a combination: {got.strip()!r}")
    elif "conflicts with --no-mock" in got:
        ok("--mock-fault alone reaches the gateway check, so the pair guards are specific")
    else:
        bad(f"--mock-fault alone must reach the gateway check, got: {got.strip()!r}")

    # The `key` step: the #295/U7 task list (`ctrl-t`) is reachable ONLY by a keypress and recorded
    # `capture: DEFERRED` because this vocabulary had no such step. (`ctrl-o` is exercised here as a
    # BYTE only — it opens the full-screen transcript view, which is deliberately uncapped, so it is
    # NOT the U6 fold witness; see the block comment on `_KEY_RE`.) Assert the BYTES, not the
    # acceptance: a step that parsed but sent the wrong byte would record a capture whose manifest
    # claims a keystroke the side never received. `ctrl-a` is 0x01 and `ctrl-t` 0x14, so an off-by-one
    # or an `ord()` slip cannot pass.
    for name, want in (("ctrl-o", 0x0f), ("c-t", 0x14), ("CTRL-A", 0x01), ("esc", 0x1b)):
        got = _key_bytes(name)
        if got == bytes([want]):
            ok(f"the `key` step sends {name!r} as the control byte 0x{want:02x}")
        else:
            bad(f"`key {name}` must send 0x{want:02x}, got {got!r}")
    # A name outside `ctrl-<letter>` (and the one `esc` above) is REJECTED, so a typo cannot
    # silently press something else. `enter` and `tab` are the two the U6 fold would NEED — it is
    # reached by `Enter` on a focused block, not by a control byte — so they are listed here to pin
    # that this step cannot press them: a later reader must add a step kind rather than assume
    # `key enter` quietly works. `esc` sat in THIS list until #662: u7 needed the open task-list
    # panel closed so the Ctrl-C guard row had somewhere to be drawn, and ESC is the product's own
    # dismissal for it (`crates/jack-cli/src/interactive.rs:4724`). It is accepted now, but only as
    # that one exact name — `escape`, `ESC ` padded, and every arrow/function key still refuse, so
    # the "a key is a byte the side really receives" rule is intact.
    for name in ("ctrl-", "ctrl-1", "ctrl-oo", "", "enter", "tab", "shift-tab", "escape",
                 "esc-", "esc esc"):
        try:
            _key_bytes(name)
        except SystemExit:
            ok(f"`key` rejects {name!r} instead of guessing a byte")
        else:
            bad(f"`key {name!r}` must be rejected, not mapped to some byte")

    # The #295/U8 long-reply scenario: a DIFFERENT text turn (the same SSE shape, a wider body) and
    # a comparison that refuses to pair it with a short-reply capture even when the script labels
    # and the tool key are identical. Without this arm the new key could be written to a manifest
    # and never read, which is a scenario stored but not enforced.
    if len(MOCK_REPLY_LONG) > ROW_WRAP and MOCK_REPLY_LONG.startswith(MOCK_REPLY):
        ok("the long reply exceeds the fold budget and still leads with the mock's first token")
    else:
        bad(f"the long reply must exceed ROW_WRAP and start with {MOCK_REPLY!r}: "
            f"{len(MOCK_REPLY_LONG)} chars, {MOCK_REPLY_LONG[:24]!r}")
    if b"PARITYOK" in _sse_body(MOCK_REPLY_LONG) and \
            _sse_body(MOCK_REPLY_LONG) != _sse_body(MOCK_REPLY):
        ok("the long-reply turn carries its own body, distinct from the short-reply turn")
    else:
        bad("the long-reply turn must serve a body the short-reply turn does not")
    with tempfile.TemporaryDirectory() as td:
        long_dir = os.path.join(td, "long")
        short_dir = os.path.join(td, "short")
        st = [("paint", ""), ("type hello world", "")]
        grids = [("paint", "\u2502 PARITYOK"), ("type hello world", "\u2502 PARITYOK")]
        record_baseline(long_dir, st, grids, "jack", True, cols=160, rows=40,
                        mock_reply=MOCK_REPLY_LONG_NAME)
        record_baseline(short_dir, st, grids, "jack", True, cols=160, rows=40)
        try:
            compare_captures(long_dir, short_dir)
            bad("a mock-reply mismatch must not compare")
        except SystemExit as e:
            if e.code == 2:
                ok("a mock-reply mismatch is exit 2, never a PASS")
            else:
                bad(f"a mock-reply mismatch must exit 2 for the CI wrapper, got {e.code}")

    # The #295/U8 NEWLINE scenario. The long reply above witnesses the BUDGET FOLD and, because it
    # deliberately carries no interior newline, is structurally silent about the newline indent. The
    # failure mode this arm exists to prevent is the same one the long-reply arm guards: a name
    # accepted by the CLI, recorded in a manifest, and never actually served — a scenario stored but
    # not enforced. Each assertion below is a property the scenario is worthless without.
    lines = MOCK_REPLY_LINES.split("\n")
    if len(lines) > 1:
        ok("the newline reply is more than one logical line, so a row break comes from a newline")
    else:
        bad(f"the newline reply must carry interior newlines: {MOCK_REPLY_LINES!r}")
    over = [ln for ln in lines if len(ln) > MOCK_REPLY_LINE_MAX]
    if not over and MOCK_REPLY_LINE_MAX < ROW_WRAP:
        ok("every newline-reply line is short enough that the budget fold cannot produce its rows")
    else:
        bad(f"a newline-reply line may not reach the budget ({MOCK_REPLY_LINE_MAX} < {ROW_WRAP}): "
            f"{over!r}")
    if MOCK_REPLY_LINES.startswith(MOCK_REPLY):
        ok("the newline reply leads with the mock's first token, so the submit settle still fires")
    else:
        bad(f"the newline reply must start with {MOCK_REPLY!r} (the settle token): "
            f"{MOCK_REPLY_LINES[:24]!r}")
    # Distinct from BOTH neighbours: the short turn and the long one. A `lines` scenario that
    # served either body would be a second name for a capture that already exists.
    bodies = {MOCK_REPLY_LONG_NAME: _sse_body(MOCK_REPLY_LONG),
              MOCK_REPLY_LINES_NAME: _sse_body(MOCK_REPLY_LINES)}
    if len(set(bodies.values())) == len(bodies) and \
            set(bodies.values()).isdisjoint({_sse_body(MOCK_REPLY)}):
        ok("the newline-reply turn carries its own body, distinct from both neighbours")
    else:
        bad("the newline reply must serve a body neither the short nor the long turn serves")
    if sorted(MOCK_REPLY_BY_NAME) == sorted([MOCK_REPLY_LONG_NAME, MOCK_REPLY_LINES_NAME,
                                             MOCK_REPLY_MARKED_NAME, MOCK_REPLY_FENCE_NAME,
                                             MOCK_REPLY_QUOTE_NAME, MOCK_REPLY_PARA_NAME,
                                             MOCK_REPLY_WORDS_NAME]):
        ok("every accepted --mock-reply name maps to a body the gateway can serve")
    else:
        bad(f"the accepted names and the served bodies have drifted: {sorted(MOCK_REPLY_BY_NAME)!r}")

    # The #295/U8 MARKDOWN scenario. Same failure mode as its two siblings — a name accepted,
    # recorded, and never served — plus one of its own: a scenario that claims to exercise the
    # general path while its text is marker-free, which would quietly re-prove the fast path.
    marked_lines = MOCK_REPLY_MARKED.split("\n")
    if len(marked_lines) > 1:
        ok("the markdown reply spans several logical lines")
    else:
        bad(f"the markdown reply must carry interior newlines: {MOCK_REPLY_MARKED!r}")
    over = [ln for ln in marked_lines if len(ln) > MOCK_REPLY_LINE_MAX]
    if not over:
        ok("no markdown-reply line reaches the per-line budget, so no row comes from a fold")
    else:
        bad(f"a markdown-reply line must stay under {MOCK_REPLY_LINE_MAX} chars so the fold "
            f"cannot produce its rows: {over!r}")
    if MOCK_REPLY_MARKED.startswith(MOCK_REPLY):
        ok("the markdown reply leads with the mock's first token, so the submit settle still fires")
    else:
        bad(f"the markdown reply must start with {MOCK_REPLY!r} (the settle token): "
            f"{MOCK_REPLY_MARKED[:24]!r}")
    # It must actually carry BOTH markers, or the rule it feeds would pass on text that never took
    # the general path — the one way this scenario can be worthless while looking correct.
    if _has_markdown_marker(MOCK_REPLY_MARKED):
        ok("the markdown reply trips the fast-path guard, so the general path really runs")
    else:
        bad("the markdown reply carries no marker, so it would take the plain-text fast path and "
            "witness nothing about styling")
    if ("## " + MOCK_MARK_HEADING) in MOCK_REPLY_MARKED and \
            ("- " + MOCK_MARK_BULLET) in MOCK_REPLY_MARKED:
        ok("the markdown reply carries both the heading and the list-item marker the rule reads")
    else:
        bad(f"the markdown reply must carry `## {MOCK_MARK_HEADING}` and `- {MOCK_MARK_BULLET}`: "
            f"{MOCK_REPLY_MARKED!r}")
    # And the two neighbours must NOT trip it, or their captures would stop being fast-path
    # evidence the moment this scenario was added.
    fast = [n for n, t in ((MOCK_REPLY_LONG_NAME, MOCK_REPLY_LONG),
                           (MOCK_REPLY_LINES_NAME, MOCK_REPLY_LINES)) if _has_markdown_marker(t)]
    if not fast:
        ok("both earlier replies stay marker-free, so their grids remain fast-path evidence")
    else:
        bad(f"these scenarios must stay marker-free or their captures change meaning: {fast!r}")
    # Distinct from every neighbour: a `marked` scenario serving an existing body would be a second
    # name for a capture that already exists.
    all_bodies = {MOCK_REPLY_LONG_NAME: _sse_body(MOCK_REPLY_LONG),
                  MOCK_REPLY_LINES_NAME: _sse_body(MOCK_REPLY_LINES),
                  MOCK_REPLY_MARKED_NAME: _sse_body(MOCK_REPLY_MARKED)}
    if len(set(all_bodies.values())) == len(all_bodies) and \
            set(all_bodies.values()).isdisjoint({_sse_body(MOCK_REPLY)}):
        ok("the markdown turn carries its own body, distinct from every neighbour")
    else:
        bad("the markdown reply must serve a body no other scenario serves")

    # The #295/U1 STREAMED-REASONING scenario. The failure mode is the one every axis here guards:
    # a flag accepted, recorded in a manifest, and never actually served — a capture that claims to
    # witness reasoning while its wire carried none. Each assertion is a property the scenario is
    # worthless without.
    thinking_body = _sse_thinking_body(MOCK_REPLY, MOCK_THINKING)
    if b"thinking_delta" in thinking_body and b'"thinking"' in thinking_body:
        ok("the reasoning turn streams a thinking_delta block (the frame U1 is about)")
    else:
        bad("the reasoning turn must carry a thinking_delta frame, or no grid can witness U1")
    if b"thinking_delta" not in _sse_body(MOCK_REPLY) and \
            b"thinking_delta" not in _sse_tool_body("t1", "Read", "{}"):
        ok("no other scenario streams thinking, so a text-only grid stays structurally silent on U1")
    else:
        bad("the text and tool turns must never stream thinking: that would be an unrecorded axis")
    if b'"text_delta"' in thinking_body and MOCK_REPLY.encode() in thinking_body:
        ok("the reasoning turn still serves the ordinary answer, so the answer row is unchanged")
    else:
        bad("the reasoning turn must keep the ordinary reply as its answer text")
    if len(MOCK_THINKING) > ROW_WRAP:
        ok("the reasoning text exceeds the row budget, so collapsing it is observable")
    else:
        bad(f"the reasoning text must exceed ROW_WRAP ({ROW_WRAP}) to distinguish collapse from "
            f"inline printing: {len(MOCK_THINKING)} chars")
    if b"thinking_delta" not in _sse_body(MOCK_THINKING):
        ok("the reasoning text is never served as the ANSWER body (the axis cannot leak)")
    else:
        bad("the reasoning text must not be reachable as a reply body")

    with tempfile.TemporaryDirectory() as td:
        think_dir = os.path.join(td, "think")
        plain_dir = os.path.join(td, "plain")
        record_baseline(think_dir, st, grids, "jack", True, cols=160, rows=40,
                        mock_thinking=MOCK_THINKING_NAME)
        record_baseline(plain_dir, st, grids, "jack", True, cols=160, rows=40)
        try:
            compare_captures(think_dir, plain_dir)
            bad("a reasoning capture compared against a text-only one must not PASS")
        except SystemExit as e:
            if e.code == 2:
                ok("a thinking-vs-text-only mismatch is exit 2, never a PASS")
            else:
                bad(f"a thinking-vs-text-only mismatch must exit 2 for the CI wrapper, got {e.code}")
        # And the positive control: the SAME scenario on both sides must still compare, or the
        # refusal above could be hiding a guard that fires on everything.
        try:
            compare_captures(think_dir, think_dir)
            ok("two reasoning captures of one scenario are still comparable")
        except SystemExit as e:
            bad(f"a reasoning capture must diff against itself, got exit {e.code}")
    with tempfile.TemporaryDirectory() as td:
        lines_dir = os.path.join(td, "lines")
        long_dir = os.path.join(td, "long")
        st = [("paint", ""), ("type hello world", "")]
        grids = [("paint", "\u2502 PARITYOK"), ("type hello world", "\u2502 PARITYOK")]
        record_baseline(lines_dir, st, grids, "jack", True, cols=160, rows=40,
                        mock_reply=MOCK_REPLY_LINES_NAME)
        record_baseline(long_dir, st, grids, "jack", True, cols=160, rows=40,
                        mock_reply=MOCK_REPLY_LONG_NAME)
        try:
            compare_captures(lines_dir, long_dir)
            bad("a newline-reply capture compared against a long-reply one must not PASS")
        except SystemExit as e:
            if e.code == 2:
                ok("a newline-vs-long reply mismatch is exit 2, never a PASS")
            else:
                bad(f"a newline-vs-long mismatch must exit 2 for the CI wrapper, got {e.code}")

    # The #295/U3 FAULT scenario. Two properties the scenario is worthless or dangerous without:
    # a status the retry ladder RETRIES would make every capture a different grid, and a body
    # carrying the reply token would let a capture's settle predicate pass against a FAILED turn.
    if MOCK_FAULT_CODE not in (502, 503, 504):
        ok("the fault status is NON-transient, so the turn fails on the first call (#295/U3)")
    else:
        bad(f"a retried status ({MOCK_FAULT_CODE}) puts the retry ladder in every U3 capture")
    if MOCK_REPLY.encode() not in MOCK_FAULT_BODY:
        ok("the fault body never carries the reply token, so a failed turn cannot settle a capture")
    else:
        bad("the fault body must not contain the reply token: a failed turn would look settled")
    try:
        fdoc = json.loads(MOCK_FAULT_BODY)
        if fdoc.get("type") == "error" and fdoc.get("error", {}).get("message"):
            ok("the fault body is the gateway's JSON error shape, which is what the decoder reads")
        else:
            bad(f"the fault body must be an error shape: {fdoc!r}")
    except ValueError:
        bad("the fault body must be valid JSON: the gateway serves it as application/json")

    with tempfile.TemporaryDirectory() as td:
        fault_dir = os.path.join(td, "fault")
        ok_dir = os.path.join(td, "ok")
        st = [("paint", ""), ("type hi", ""), ("submit", "")]
        fgrid = [("paint", "jack \u00b7 m \u00b7 /x \u00b7 main"), ("type hi", "\u276f hi"),
                 ("submit", "provider: HTTP 400")]
        ogrid = [("paint", "jack \u00b7 m \u00b7 /x \u00b7 main"), ("type hi", "\u276f hi"),
                 ("submit", "\u2502 PARITYOK")]
        record_baseline(fault_dir, st, fgrid, "jack", True, cols=160, rows=40,
                        mock_fault=MOCK_FAULT_NAME)
        record_baseline(ok_dir, st, ogrid, "jack", True, cols=160, rows=40)
        try:
            compare_captures(fault_dir, ok_dir)
            bad("a failed-turn capture compared against a successful one must not PASS")
        except SystemExit as e:
            if e.code == 2:
                ok("a fault-vs-success mismatch is exit 2, never a PASS (#295/U3)")
            else:
                bad(f"a fault-vs-success mismatch must exit 2 for the CI wrapper, got {e.code}")
        # The positive control, so the refusal above cannot be a guard that fires on everything.
        try:
            compare_captures(fault_dir, fault_dir)
            ok("two captures of the SAME fault scenario are still comparable")
        except SystemExit as e:
            bad(f"a fault capture must diff against itself, got exit {e.code}")

    # #321: the pins are a SET. Deleting either key silently unpins a fixture — the failure mode
    # is a green gate over a grid that embedded the capture time — so both arms assert on the
    # mutable set and on the validator, not on prose.
    if _render_pins_ok(PINNED_RENDER_ENV):
        ok("the render pin set carries BOTH axes: header clock and elapsed spinner frame (#321)")
    else:
        bad(f"the render pin set must carry both axes, got {PINNED_RENDER_ENV!r}")
    if not _render_pins_ok({"JACK_TUI_CLOCK": "00:00:00Z"}):
        ok("a clock-only pin set is rejected (the elapsed axis is not optional)")
    else:
        bad("a clock-only pin set must be rejected: the status row would step with capture timing")

    # --- #421: the `submit` step settles on the TURN STATE, not on silence. A Ctrl-C sent while
    # the in-flight status row is still up INTERRUPTS the turn (no `[note]`); the idle first press
    # paints one. Two re-records of ONE binary disagreed on exactly that row because the harness
    # sampled before the turn finished. The predicate must read BOTH products' running shapes as
    # running and both idle shapes as finished — otherwise the gate would either hang or settle
    # early on a still-running turn.
    jack_active = "jack · m · /x · main\n❯\njack ▸ .oOo. Thinking… · esc to interrupt"
    ref_active = "❯\n✻ Cogitating…\n  ? for shortcuts"
    jack_idle = "jack · m · /x · main\n❯\n↑↓ scroll · / cmds · ⇥ complete · ^C cancel · ^D exit"
    ref_idle = "❯\n  ? for shortcuts                ● high ·"
    if turn_in_flight(jack_active) and turn_in_flight(ref_active):
        ok("#421: an in-flight status row reads as a RUNNING turn (Jack and reference)")
    else:
        bad(f"an in-flight turn must read as running: "
            f"{turn_in_flight(jack_active)}/{turn_in_flight(ref_active)}")
    if not turn_in_flight(jack_idle) and not turn_in_flight(ref_idle):
        ok("#421: an idle composer reads as FINISHED (both products)")
    else:
        bad(f"an idle composer must read as finished: "
            f"{turn_in_flight(jack_idle)}/{turn_in_flight(ref_idle)}")
    # The idle gate is a SETTLE predicate, not a comparison bypass: a settled frame that genuinely
    # drops the `[note]` row must still report DIFFERENT, so the re-record arm keeps failing a
    # broken capture after the race is removed.
    with tempfile.TemporaryDirectory() as td:
        settle_a, settle_b = os.path.join(td, "a"), os.path.join(td, "b")
        st = [("ctrl-c", "")]
        settled = ("jack · m · /x · main\n❯\n"
                   "↑↓ scroll · / cmds · ⇥ complete · ^C cancel · ^D exit\n"
                   "[note] Press Ctrl-C again to exit")
        record_baseline(settle_a, st, [("ctrl-c", settled)], "jack", True, cols=160, rows=40)
        record_baseline(settle_b, st, [("ctrl-c", settled)], "jack", True, cols=160, rows=40)
        if all(not d for _, _, d in compare_captures(settle_a, settle_b)[1]):
            ok("#421: two settled ctrl-c frames of one binary compare IDENTICAL")
        else:
            bad("two settled ctrl-c frames of one binary must compare identical")
        no_note = settled.replace("\n[note] Press Ctrl-C again to exit", "")
        record_baseline(settle_b, st, [("ctrl-c", no_note)], "jack", True, cols=160, rows=40)
        if any(d for _, _, d in compare_captures(settle_a, settle_b)[1]):
            ok("#421: a settled frame that DROPS the [note] row still reads DIFFERENT")
        else:
            bad("a settled frame missing the [note] row must still be a detectable difference")

    # --- #482: `TurnSettled` clears the live row before the caller's `TurnFinished` paints the
    # settled outcome, and the silent gap renders as the idle hints. The submit settle must not
    # accept that gap as final: when the driven turn has a known outcome row, wait for the label
    # itself (a bounded state check, not a longer quiet window). The fixture's Jack turn always
    # ends StopGatePrevented, so that sentence is its terminal state.
    settled_gate = f"jack · m · /x · main\n❯\n{_STOP_GATE_PREVENTED}"
    if not settled_outcome(jack_idle, _STOP_GATE_PREVENTED):
        ok("#482: the idle-hints gap between TurnSettled and TurnFinished is NOT a settle")
    else:
        bad("#482: the idle-hints gap must not satisfy the settled-outcome predicate")
    if settled_outcome(settled_gate, _STOP_GATE_PREVENTED):
        ok("#482: the painted StopGatePrevented row IS the settle")
    else:
        bad("#482: the painted outcome row must satisfy the settled-outcome predicate")

    # --- #421-paint (job 155476): the paint snapshot must wait for the BANNER, not the composer.
    # The composer is in the construction frame; Jack's identity header (`jack · …`) is filled by
    # the runner AFTER the tool/MCP setup, so a paint predicate satisfied by the composer alone
    # snapshots a headerless screen. Two records of ONE binary then differ by exactly the
    # `<BANNER>` row (job 155476: capture had the header, its re-record did not, DIFFERENT on an
    # otherwise identical image). Pin the two signals APART so a future edit cannot merge them.
    composer_only = " ██╗  █████╗\n\n❯\n? for shortcuts"
    with_header = " ██╗  █████╗\njack · m · /x · main\n❯\n? for shortcuts"
    ref_box = ("╭─── claude-local ───╮\n│ Welcome back!      │\n"
               "╰────────────────────╯\n❯\n↑↓ scroll")
    if _composer_visible(composer_only) and not _banner_visible(composer_only):
        ok("#421: a composer frame with no header is NOT banner-ready (the paint race)")
    else:
        bad("the composer must not read as the banner — the paint snapshot would be headerless: "
            f"composer={_composer_visible(composer_only)} banner={_banner_visible(composer_only)}")
    if _banner_visible(with_header) and _banner_visible(ref_box):
        ok("#421: a Jack identity header AND the reference welcome box are both banner-ready")
    else:
        bad(f"a frame carrying a banner must be banner-ready: "
            f"jack={_banner_visible(with_header)} ref={_banner_visible(ref_box)}")

    # --- #422: the committed chain's NEWEST entry is the operand the CI slice-diff arm scores
    # every TUI MR against (`ls -d conformance/fixtures/tui/capture-160x40/[0-9]*/ | sort |
    # tail -1`), so assert the two properties that make its verdict a measurement instead of a
    # constant: the fixture LOADS, and the entry point the arm actually calls prints BOTH
    # verdicts — IDENTICAL against itself, DIFFERENT against a one-row perturbation. The arm lost
    # the first property silently for six days (#422): a baseline recorded at an older render made
    # it print DIFFERENT on every run, which no reader can distinguish from a moved render.
    fx = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                      "..", "fixtures", "tui", "capture-160x40")
    chain = sorted(n for n in (os.listdir(fx) if os.path.isdir(fx) else [])
                   if re.fullmatch(r"[0-9]+-[A-Za-z0-9._-]+", n))
    if not chain:
        bad(f"#422: no numbered capture chain under {fx!r} — the slice-diff arm has no operand")
    else:
        newest = os.path.join(fx, chain[-1])
        got = io.StringIO()
        try:
            with contextlib.redirect_stdout(got):
                rc_same = run_capture_diff(newest, newest)
        except SystemExit as exc:
            rc_same = None
            got.write(f"refused: {exc}")
        same = got.getvalue()
        if rc_same == 0 and "CAPTURE DIFF: IDENTICAL — all 4 step(s) match at 160x40." in same:
            ok(f"#422: the newest chain entry ({chain[-1]}) loads as a 160x40 capture and diffs "
               f"IDENTICAL against itself")
        else:
            bad(f"#422: {chain[-1]} must be a loadable 160x40 capture that matches itself: "
                f"rc={rc_same} output={same[-300:]!r}")
        with tempfile.TemporaryDirectory() as td:
            planted = os.path.join(td, "planted")
            shutil.copytree(newest, planted)
            with open(os.path.join(planted, "manifest.json")) as f:
                pman = json.load(f)
            pstep = _step_file(planted, pman["script"][0])
            with open(pstep) as f:
                prows = f.read().rstrip("\n").split("\n")
            prows[0] = prows[0][:-1] + ("X" if prows[0][-1:] != "X" else "Y")
            with open(pstep, "w") as f:
                f.write("\n".join(prows))
            got = io.StringIO()
            with contextlib.redirect_stdout(got):
                rc_plant = run_capture_diff(newest, planted)
            moved = got.getvalue()
            if rc_plant == 1 and "CAPTURE DIFF: DIFFERENT — 1 of 4 step(s) differ" in moved:
                ok("#422: the same entry point reports DIFFERENT for a one-row perturbation of "
                   "the committed entry (both verdicts on demand)")
            else:
                bad(f"#422: a one-row perturbation of {chain[-1]} must read DIFFERENT: "
                    f"rc={rc_plant} output={moved[-300:]!r}")

        # The operational guarantee, asserted on the REAL entry: the same capture with the
        # operator's login swapped for another host's is still IDENTICAL, because the speaker nick
        # is masked on the way IN to the comparison (entries committed before the mask store the
        # literal recording login, and a runner would otherwise red every older entry for a reason
        # that is not the render). Newer entries store the mask's own `<n>` (the writer masks as it
        # records, `_TRANSCRIPT_NICK` at line 3612), so the operand is READ OFF THE ROW rather than
        # hardcoded: pinning one literal here silently loses the operand the day the writer starts
        # masking, which is exactly how this arm broke (#795).
        with tempfile.TemporaryDirectory() as td:
            host = os.path.join(td, "other-host")
            shutil.copytree(newest, host)
            swapped = 0
            operand = None
            for fn in sorted(os.listdir(host)):
                if not fn.endswith(".txt") or fn.endswith(".raw.txt"):
                    continue
                with open(os.path.join(host, fn)) as f:
                    body = f.read()
                rows = []
                for row in body.split("\n"):
                    m = _TRANSCRIPT_NICK.match(row)
                    if m:
                        operand = m.group(2)
                        row = f"{m.group(1)}<{operand} swapped>{row[m.end():]}"
                    rows.append(row)
                with open(os.path.join(host, fn), "w") as f:
                    f.write("\n".join(rows))
                if any(_TRANSCRIPT_NICK.match(r) for r in rows):
                    swapped += 1
            got = io.StringIO()
            with contextlib.redirect_stdout(got):
                rc_host = run_capture_diff(newest, host)
            same_host = got.getvalue()
            if not swapped:
                bad(f"#795: no `[hh:mm] <nick> ` row in {chain[-1]} — the host-nick arm has no "
                    "operand")
            elif rc_host == 0 and "CAPTURE DIFF: IDENTICAL" in same_host:
                ok("#795: the same capture under another host's login still reads IDENTICAL "
                   f"({swapped} file(s), nick `<{operand}>` swapped)")
            else:
                bad(f"#795: a host-login swap in {chain[-1]} must stay IDENTICAL: "
                    f"rc={rc_host} output={same_host[-300:]!r}")
            # The NEGATIVE control that keeps the arm above honest: the mask must be the reason
            # the swap reads IDENTICAL, not luck. Blank the mask and the SAME swap must now
            # DIFFER — so an arm that silently stopped exercising the nick reds here.
            saved = _TRANSCRIPT_NICK
            globals()["_TRANSCRIPT_NICK"] = re.compile(r"^(\s*\[\d{1,2}:\d{2}\]\s)(?!x)")
            try:
                got = io.StringIO()
                with contextlib.redirect_stdout(got):
                    rc_off = run_capture_diff(newest, host)
                off = got.getvalue()
            finally:
                globals()["_TRANSCRIPT_NICK"] = saved
            if rc_off == 1 and "CAPTURE DIFF: DIFFERENT" in off and same_host != off:
                ok("#795: with the nick mask disabled the same host swap DOES differ (the mask is "
                   "load-bearing, not accidental)")
            else:
                bad("#795: a host swap must differ with the nick mask disabled: "
                    f"rc={rc_off} output={off[-300:]!r}")

    if fails:
        print(f"SELF-TEST FAIL: {fails} case(s) failed.", file=sys.stderr)
        return 1
    print("SELF-TEST PASS: normalisation masks legible noise and keeps content; the diff fires on a "
          "diverged step, an empty grid, and an exit mismatch; the U6 tool turn emits a tool_use "
          "block the text turn never does; a capture writes a masked step AND a raw-grid sidecar "
          "that keeps the call row normalisation erases, --diff ignores the sidecar, the "
          "render pin set carries both the header clock and the elapsed spinner frame, and the "
          "submit step settles on the turn STATE so a Ctrl-C is never a race (#421); every wait "
          "now declares itself, and an expired REQUIRED wait fails the job naming the wait and its "
          "cap while a best-effort expiry stays tolerated (#662 Option 1); the paint step "
          "waits for the BANNER, not the composer, so a re-record is never headerless (job 155476); "
          "the committed chain's newest capture loads as a 160x40 operand and the arm's entry point "
          "prints both verdicts on it (#422); a pty read that splits a multi-byte rune is HELD "
          "across reads, not replaced with U+FFFD (#442 u6 torn rule); and the speaker colour rule "
          "grades the DARK and LIGHT tables as two values of one relationship contract, each "
          "rejecting the other's palette and an unknown table refused by name (#319 slice 4).")
    return 0


def usage():
    print(__doc__.strip(), file=sys.stderr)


def main(argv):
    if not argv:
        usage()
        return 2
    if argv[0] == "--self-test":
        return self_test()
    if argv[0] in ("-h", "--help"):
        usage()
        return 0

    ref = jack = script = outdir = baseline = record = diff = label = mock_tool = None
    mock_reply = None
    mock_thinking = None
    mock_fault = None
    # #662 step 2: the SLOW-REPLY control. Non-zero only under an explicit
    # `--mock-delay`, so every existing scenario is byte-identical.
    mock_delay = 0.0
    theme = None
    debug_sink = None
    cols, rows = DEFAULT_COLS, DEFAULT_ROWS
    settle, ready, exit_wait, attempts = DEFAULT_SETTLE, DEFAULT_READY, DEFAULT_EXIT, 3
    # #662 step 2: the reduced window for settles that a state-based wait has already vouched
    # for. `--settle-backed` overrides it; `--settle-backed 0` disables the split (every settle
    # takes the full `--settle` floor), which is how a bisect proves the split — and only the
    # split — is what moved a capture.
    settle_backed = DEFAULT_SETTLE_BACKED
    turn_wait, use_mock = DEFAULT_TURN, True
    i = 0
    while i < len(argv):
        k = argv[i]
        v = argv[i + 1] if i + 1 < len(argv) else None
        if k == "--ref":
            ref = v
        elif k == "--jack":
            jack = v
        elif k == "--script":
            script = v
        elif k == "--outdir":
            outdir = v
        elif k == "--baseline":
            baseline = v
        elif k == "--record":
            record = v
        elif k == "--diff":
            # Two positional values, unlike the pair-wise flags above; the extra one is consumed
            # here so the loop's `i += 2` stays uniform.
            if v is None or i + 2 >= len(argv):
                sys.exit("tui_parity_gate: --diff needs BEFORE_DIR and AFTER_DIR")
            diff = (v, argv[i + 2])
            i += 1
        elif k == "--label":
            label = v
        elif k == "--debug-sink":
            # #662: the u7 measurement, not a capture input. It enables Jack's own `--debug`
            # sink (a FILE -- `crates/jack-cli/src/main.rs`, installed process-wide via
            # `jack_provider::debug`) and reads it back after the drive, so the worker-pool
            # lines carry timestamps and the ~30 s can be PLACED at the seam that spends it.
            # The reference side never receives it, and no wait, bound or assertion reads it.
            debug_sink = v
        elif k == "--cols":
            cols = int(v)
        elif k == "--rows":
            rows = int(v)
        elif k == "--settle":
            settle = float(v)
        elif k == "--settle-backed":
            # #662 step 2: `0` disables the split (every settle takes the full `--settle` floor),
            # so a bisect can prove the split — and only the split — is what moved a capture.
            settle_backed = float(v) or None
        elif k == "--ready":
            ready = float(v)
        elif k == "--exit-wait":
            exit_wait = float(v)
        elif k == "--turn-wait":
            turn_wait = float(v)
        elif k == "--attempts":
            attempts = int(v)
        elif k == "--mock-tool":
            mock_tool = v
        elif k == "--theme":
            theme = v
        elif k == "--mock-delay":
            # #662 step 2: serve MODEL calls this many seconds late. Startup health probes are
            # unaffected (see `_MockGateway`), so the only thing the delay moves is the turn
            # reply — which is what makes the negative control deterministic instead of a race.
            mock_delay = float(v)
        elif k == "--mock-reply":
            mock_reply = v
        elif k == "--mock-thinking":
            # A BOOLEAN flag, so it takes no value and advances by ONE — the same misparse that
            # bit `--no-mock` (see below) would otherwise swallow the flag after it. It records a
            # NAME (not `True`), because the manifest key is read back by `--diff` and a bare
            # boolean would print as `True` in a refusal where every other axis prints a scenario.
            mock_thinking = MOCK_THINKING_NAME
            i += 1
            continue
        elif k == "--mock-fault":
            # A BOOLEAN flag for the same reason `--mock-thinking` is one: it takes no value, so it
            # must advance by ONE or it swallows the flag after it. It records a NAME, not `True`,
            # so the `--diff` refusal prints a scenario like every other axis.
            mock_fault = MOCK_FAULT_NAME
            i += 1
            continue
        elif k == "--no-mock":
            # A BOOLEAN flag takes no value, so it must advance by ONE, not by the loop's usual
            # two. Advancing by two swallowed the flag after it: `--no-mock --mock-tool Read`
            # consumed "Read" as if it were --no-mock's argument, then rejected the *following*
            # option with `unknown option 'Read'` — a usage error naming the wrong token, from a
            # command line that was correct. Measured on main 5d857875 with three flag pairs
            # (`--mock-tool`, `--mock-reply`, and `--mock-reply` last), all of which misparsed;
            # with the flag in LAST position the command line happened to work, which is how it
            # survived. `continue` skips the shared `i += 2` below.
            use_mock = False
            i += 1
            continue
        else:
            sys.exit(f"tui_parity_gate: unknown option {k!r}")
        i += 2
    if diff:
        # Pure text comparison: no PTY, no pyte, no --script (both manifests name it already).
        # Every CAPTURE-INPUT axis is refused here too, not just the path flags: `--theme` changes
        # what a capture paints and `--mock-*` changes what the script renders, so accepting either
        # alongside `--diff` would silently ignore a flag the caller believed was in force. Both
        # captures' manifests already carry those axes, and `compare_captures` is what enforces
        # them — which is why the flags have nothing to do here.
        if any(x is not None for x in (ref, jack, baseline, record, outdir, label, theme,
                                       mock_tool, mock_reply, mock_thinking, mock_fault,
                                       debug_sink)):
            sys.exit("tui_parity_gate: --diff compares two recorded captures; it takes neither "
                     "--jack/--ref nor --baseline/--record/--outdir, nor a capture input such as "
                     "--theme or --mock-* (both manifests already name those axes)")
        return run_capture_diff(*diff)
    if label and not record:
        sys.exit("tui_parity_gate: --label is provenance for a --record capture; without "
                 "--record it would label nothing")
    if not (jack and script and (ref or baseline or record)):
        usage()
        return 2
    if debug_sink and not record:
        # #662: the sink exits so the measurement can be read back, and a session that never
        # exits would leave a file with nothing to read. A `--baseline`/`--ref` run on the
        # reference side has no sink at all, so an instrumented run is a `--record` run.
        sys.exit("tui_parity_gate: --debug-sink is instrumentation for a --record capture; "
                 "it needs --record")
    if cols <= 0 or rows <= 0:
        sys.exit(f"tui_parity_gate: --cols/--rows must be positive, got {cols}x{rows}")
    if ref and (baseline or record):
        sys.exit("tui_parity_gate: --ref is the live oracle; it cannot be combined with "
                 "--baseline/--record (the recorded oracle IS the reference)")
    if theme is not None:
        # #319 slice 4: the PALETTE axis. A capture rendered under one table must never be diffed
        # against one rendered under the other — every colour cell would differ, and the diff would
        # report a palette change as a layout defect. Like the other axes it is a CAPTURE input
        # (`--record`), because it changes what the unit under test paints.
        if not record:
            sys.exit("tui_parity_gate: --theme is a capture input; it requires --record")
        if theme not in THEME_NAMES:
            sys.exit(f"tui_parity_gate: unsupported --theme {theme!r}; the gate knows "
                     f"{list(THEME_NAMES)!r}")
    if mock_tool is not None:
        # The U6 tool turn is a CAPTURE input: only Jack runs under the mock (the reference
        # ignores it), so a parity run against a baseline could never compare the tool row.
        if not record:
            sys.exit("tui_parity_gate: --mock-tool is a capture input; it requires --record")
        if not use_mock:
            sys.exit("tui_parity_gate: --mock-tool needs the mock gateway; it conflicts "
                     "with --no-mock")
        if mock_tool not in MOCK_TOOL_NAMES:
            sys.exit(f"tui_parity_gate: unsupported --mock-tool {mock_tool!r}; the gate knows "
                     f"{sorted(MOCK_TOOL_NAMES)!r}")
    if mock_reply is not None:
        # Same contract one axis over (#295/U8): the long reply is a CAPTURE input, because only
        # Jack runs under the mock (the reference ignores it), so a parity run against a baseline
        # could never compare the fold.
        if not record:
            sys.exit("tui_parity_gate: --mock-reply is a capture input; it requires --record")
        if not use_mock:
            sys.exit("tui_parity_gate: --mock-reply needs the mock gateway; it conflicts "
                     "with --no-mock")
        if mock_reply not in MOCK_REPLY_BY_NAME:
            sys.exit(f"tui_parity_gate: unsupported --mock-reply {mock_reply!r}; the gate knows "
                     f"{sorted(MOCK_REPLY_BY_NAME)!r}")
    if mock_thinking is not None:
        # And again for the REASONING axis (#295/U1). The flag itself takes no value, so the value
        # here can only be the name the parser recorded; anything else is a bug in the parser, not
        # a caller mistake, so this arm is a guard rather than a usage error.
        if mock_thinking != MOCK_THINKING_NAME:
            sys.exit(f"tui_parity_gate: --mock-thinking recorded {mock_thinking!r}; the gate "
                     f"knows only {MOCK_THINKING_NAME!r}")
        if not record:
            sys.exit("tui_parity_gate: --mock-thinking is a capture input; it requires --record")
        if not use_mock:
            sys.exit("tui_parity_gate: --mock-thinking needs the mock gateway; it conflicts "
                     "with --no-mock")
    if mock_fault is not None:
        # And the FAULT axis (#295/U3), the same three guards: parser-recorded name, capture-only,
        # and it needs the mock gateway (a real gateway cannot be told to refuse).
        if mock_fault != MOCK_FAULT_NAME:
            sys.exit(f"tui_parity_gate: --mock-fault recorded {mock_fault!r}; the gate "
                     f"knows only {MOCK_FAULT_NAME!r}")
        if not record:
            sys.exit("tui_parity_gate: --mock-fault is a capture input; it requires --record")
        if not use_mock:
            sys.exit("tui_parity_gate: --mock-fault needs the mock gateway; it conflicts "
                     "with --no-mock")
        if mock_tool is not None:
            # A refused turn never reaches a tool call, so the two scenarios cannot both be true.
            # Refused loudly rather than silently recording a capture whose manifest claims a tool
            # row the grid cannot show.
            sys.exit("tui_parity_gate: --mock-fault refuses every model call, so it cannot "
                     "combine with --mock-tool: no tool turn can happen")
        if mock_reply is not None:
            # Same argument one axis over: the fault IS the whole answer, so no reply text is ever
            # streamed. `record_baseline` writes BOTH names into the manifest, so allowing the pair
            # would record a capture claiming a reply shape the grid cannot show — and `--diff`
            # would then refuse to pair it with any real fault capture, for a reason the operator
            # never chose.
            sys.exit("tui_parity_gate: --mock-fault refuses every model call, so it cannot "
                     "combine with --mock-reply: no reply is ever streamed")
        if mock_thinking is not None:
            # And again for reasoning: a refused call never streams a reasoning delta either.
            sys.exit("tui_parity_gate: --mock-fault refuses every model call, so it cannot "
                     "combine with --mock-thinking: no reasoning is ever streamed")

    # pyte is required; re-exec under the conventional venv if it is missing.
    try:
        import pyte  # noqa: F401
    except ImportError:
        py = os.environ.get(
            "PTYENV_PY", os.path.join(tempfile.gettempdir(), "ptyenv", "bin", "python")
        )
        if os.path.exists(py) and py != sys.executable:
            os.execv(py, [py, os.path.abspath(__file__)] + argv)
        sys.exit("tui_parity_gate: pyte missing — python3 -m venv "
                 f"{os.path.join(tempfile.gettempdir(), 'ptyenv')} && "
                 f"{os.path.join(tempfile.gettempdir(), 'ptyenv', 'bin', 'pip')} install pyte")

    steps = parse_script(script)
    cwd = fixture_cwd()
    # The U6 tool turn reads a file INSIDE the driven command's workspace (a `Read` outside it is
    # refused by design), so it is written into the clean fixture repo just before the drive. With
    # no --mock-tool the gate never touches this path.
    tool_turn = None
    if mock_tool == MOCK_TOOL_NAME:
        tool_path = os.path.join(cwd, MOCK_TOOL_FILE)
        with open(tool_path, "w", encoding="utf-8") as f:
            f.write(MOCK_TOOL_CONTENT)
        tool_turn = (MOCK_TOOL_NAME, json.dumps({"file_path": tool_path}))
    elif mock_tool == MOCK_TASK_TOOL_NAME:
        # No fixture file: the checklist travels in the call's ARGUMENTS, and nothing is read
        # from the workspace. `capture_tasks` reads only `todos`, so this is the only place the
        # panel's content can come from.
        tool_turn = (MOCK_TASK_TOOL_NAME, MOCK_TASK_INPUT)
    # A deterministic mock gateway (unless --no-mock) so the post-`submit` transcript is identical
    # on both sides; a real gateway makes even reference-vs-reference nondeterministic.
    mock = (_MockGateway(tool_turn, MOCK_REPLY_BY_NAME.get(mock_reply) if mock_reply else None,
                         MOCK_THINKING if mock_thinking else None,
                         (MOCK_FAULT_CODE, MOCK_FAULT_BODY) if mock_fault else None,
                         delay=mock_delay)
            if use_mock else None)
    endpoint = mock.url if mock else os.environ.get("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
    model = os.environ.get("ANTHROPIC_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4")
    # Jack asks a first-run workspace-trust question the reference does not; pre-record the fixture
    # as trusted in a scratch config home so the comparison is of the MAIN UI, not a modal. The
    # reference ignores JACK_CONFIG_DIR. First-run onboarding is declared non-coverage.
    jack_cfg = os.path.join(cwd, ".jack-cfg")
    os.makedirs(jack_cfg, exist_ok=True)
    with open(os.path.join(jack_cfg, "trusted-workspaces.json"), "w") as f:
        json.dump([os.path.realpath(cwd)], f)
    env = {
        # PATH is deliberately NOT overridden: the reference wrapper looks up `bun` on the
        # inherited PATH, and `/usr/bin:/bin` has neither bun nor the caller's toolchain.
        "TERM": "xterm-256color",
        "JACK_CONFIG_DIR": jack_cfg,
        "ANTHROPIC_BASE_URL": endpoint, "JACK_BASE_URL": endpoint,
        "ANTHROPIC_MODEL": model, "JACK_MODEL": model,
        "ANTHROPIC_AUTH_TOKEN": os.environ.get("ANTHROPIC_AUTH_TOKEN", "placeholder"),
        # A capture runs a real turn, so the judge path is reachable; this is NOT a judge test.
        # Unset JACK_JUDGE_URL falls back to `DEFAULT_JUDGE_URL` = 127.0.0.1:8791, the operator's
        # LIVE judge service, which is out of bounds. A CLOSED port (not mock.url, whose Messages
        # SSE body a judge POST cannot parse) refuses at once and fails open to None.
        "JACK_JUDGE_URL": "http://127.0.0.1:9",
        # And SWITCH THE VERIFICATION GATE OFF, which is a SEPARATE consequence of the same fact.
        # The judge above is deliberately unreachable, and since #445 an unavailable judge is NOT a
        # pass: it BLOCKS the tool-free turn once, injects a META correction turn, retries
        # non-streaming, then ends the turn as `StopGatePrevented`. Measured on !1440 (job 237799):
        # the submit grid drew the whole turn TWICE (`▸ thought 0s` / `[jack]` / `│ PARITYOK`,
        # twice) and closed with `the turn was ended by the verification gate (it blocked the turn
        # twice)` — so a capture was measuring the GATE, not the renderer. `crates/jack-cli/tests/
        # tui_pty.rs:1111` pins the same value in its fork env for the same reason. Safe for the
        # oracle: `project_post_turn` compares only `prompt_in_transcript`/`composer_cleared`, and
        # no committed `parity/` baseline carries a gate row.
        "JACK_VERIFY_GATE": "0",
        # #321: both render pins travel as ONE set — see `PINNED_RENDER_ENV`. Jack's
        # `[jack] HH:MM:SSZ` header reads the wall clock once per message and the status row's
        # spinner frame is `elapsed_ms / 120`, so a clock-only pin still depends on WHEN the frame
        # was captured. This pins the FRAME, not the verdict: after a `submit`, `project_post_turn`
        # compares only `prompt_in_transcript`/`composer_cleared`, so even the pinned status row is
        # outside today's compared slice — the pin exists so a future live-grid compare is not
        # timing-dependent, and changes no verdict today.
        **PINNED_RENDER_ENV,
    }

    # Each side gets its OWN fresh seeded HOME. The reference's startup FRAME is a function of
    # HOME history, not of the TUI: measured here, the SAME reference binary draws its framed
    # welcome panel on the first launch per HOME and a bare composer on later launches, so a
    # baseline recorded against one home state diverged against the other (the recorded-baseline
    # PASS control failed on exactly this). A per-side scratch HOME makes every run a first run.
    homes = tempfile.mkdtemp(prefix="tui-parity-homes-")
    ref_env = dict(env, HOME=seeded_home(homes, "ref", cwd))
    jack_env = dict(env, HOME=seeded_home(homes, "jack", cwd))
    if debug_sink:
        # #662: capture the sink for THIS session only. `--debug-file` implies Jack's debug
        # mode, which installs the process-wide sink the pool's line is written through
        # (`jack_provider::debug::install`, `crates/jack-cli/src/main.rs`); the flag goes on
        # the Jack argv, never into an env var, so the reference side of a `--record` run is
        # untouched and its frame cannot move because of this.
        os.makedirs(os.path.dirname(os.path.abspath(debug_sink)), exist_ok=True)
        jack = " ".join([jack, "--debug-file", debug_sink])
    if theme:
        # #319 slice 4: the unit under test must PAINT the table the manifest will name, or the
        # capture and its provenance disagree. `JACK_THEME` is `Theme::from_vars`' documented
        # selector (`theme.rs:252`), so this drives the product through its own public surface
        # rather than through a test hook.
        #
        # `NO_COLOR` is set to the EMPTY STRING here, not popped: an inherited one would resolve to
        # `mono()` (`theme.rs:267`, "set and non-empty"), whose band drop makes every colour
        # assertion vacuous — the capture would say "light" in the manifest and be a mono frame on
        # disk. `jack_env` override wins over the inherited parent in `child_env` (:1015), which is
        # why this is the ONE place that can neutralise it; popping from `jack_env` would have been
        # a no-op, since `env` above is a fresh literal dict and never carried the variable at all.
        # Empty, because `from_vars` treats set-but-empty as a shell artefact rather than an
        # instruction (`theme.rs:267`), so the theme selector below it is what decides.
        jack_env["NO_COLOR"] = ""
        jack_env["JACK_THEME"] = theme

    try:
        if baseline:
            ref_snaps = load_baseline(baseline, steps)
            ref_exited = ref_raw = None
        elif record:
            ref_snaps = ref_exited = ref_raw = None   # the UUT IS the oracle being recorded
        else:
            ref_snaps, ref_exited, ref_raw, ref_painted, ref_attrs = drive(
                ref.split(), steps, ref_env, settle, ready, exit_wait, attempts, turn_wait, cwd,
                cols, rows)
            # The reference is the ORACLE: if it never rendered (after retries) the run is not
            # scoreable — a blank oracle must never be read as a parity PASS (the empty-vs-broken
            # trap). The same rule holds for a recorded baseline (load_baseline exits 2).
            if not ref_painted:
                print("tui_parity_gate: INVALID — the reference oracle never rendered "
                      "(no composer after retries); the run is not scoreable.", file=sys.stderr)
                return 2
        # #482: the UUT's judge is the closed port above, so its turn settles StopGatePrevented
        # every run. Wait for that outcome row before the submit snapshot. The reference has no
        # such gate and keeps the plain idle-composer settle.
        #
        # #295/U3: NOT on the fault axis. `_STOP_GATE_PREVENTED` is the sentence a turn carries when
        # the VERIFICATION GATE ends it, and under `--mock-fault` the turn ends one layer earlier —
        # the model call is refused, so it settles in the provider arm and that sentence is never
        # painted. Keeping the wait would burn the whole `turn_wait` on every fault capture for a
        # label that cannot arrive, which is the same defect as waiting on `PARITYOK` there. The
        # fault axis instead settles on the failure itself (see the `submit` step), so it passes
        # None and takes the idle-composer settle the normal-end turn takes.
        jack_snaps, jack_exited, jack_raw, jack_painted, jack_attrs = drive(
            jack.split(), steps, jack_env, settle, ready, exit_wait, attempts, turn_wait, cwd,
            cols, rows,
            fault=bool(mock_fault),
            # #662 Option 1: the UUT is the thing being GRADED, so every wait it depends on is
            # required — a turn that never paints its reply, or never leaves the live row, is a
            # failure to measure, not a frame to record anyway.
            must_settle=True,
            # The Ctrl-C guard is REQUIRED wherever a press can produce it, which is now EVERY
            # script — u7 included. It used to be waived for any script carrying a `key` step,
            # because a view toggle (`key ctrl-t`) left a full-frame panel over the transcript and
            # the notice was emitted into a model whose frame the panel then replaced (`tui.rs:4605`
            # / `:4609`; the recording is byte-identical to the panel's, measured on all three legs
            # of jobs 272619 and 272881). The defect was the SEQUENCE, not the product: u7 now
            # closes the panel with `key esc` before its `ctrl-c` step, so the guard row is
            # paintable and this wait grades a real product answer instead of expiring into
            # `!TOLERATED`. Whether an open panel SHOULD paint the notice over itself is a product
            # question for #662, decided by the Supervisor — the harness no longer hides it behind a
            # waiver either way, so if the sequence ever regresses this wait FAILS by name.
            require_guard=True,
            # #662 step 2: the reduced window applies to the UUT only. The REFERENCE keeps the
            # full floor deliberately — it is the oracle, its frame is what the UUT is compared
            # AGAINST, and shortening the window on the oracle side could snapshot a trailing
            # repaint and report a divergence the product does not have. `None` below means
            # "no split", so the reference's own behaviour is byte-for-byte what it was on main.
            settle_backed=settle_backed)
        if debug_sink and record:
            # #662: print BEFORE the record/verdict work below, so the arc is in the trace even
            # when the capture is refused or the comparison reds. This PRINTS; it changes no
            # wait, no bound, no cap and no assertion.
            print_debug_arc(debug_sink)
        if record and not jack_painted:
            print("tui_parity_gate: INVALID — refusing to record a baseline from a unit that "
                  "never rendered; the run is not scoreable.", file=sys.stderr)
            return 2
    except (CtrlCExitFailed, UnmetRequiredWait) as e:
        # #662: both are CHECKED results, not tolerances — a guarded press that did not end the
        # unit, and a required wait whose state never arrived. Named plainly and failed here
        # rather than surfacing as a traceback, because the message IS the finding: which wait,
        # which cap, what was wanted instead of the frame that happened to be on screen.
        print(f"tui_parity_gate: FAIL — {e}", file=sys.stderr)
        return 1
    finally:
        if mock:
            mock.close()

    if record:
        record_baseline(record, steps, jack_snaps, " ".join(jack.split()), jack_exited,
                        cols, rows, label, mock_tool=mock_tool, mock_reply=mock_reply,
                        mock_thinking=mock_thinking, mock_fault=mock_fault,
                        attr_snaps=jack_attrs, theme=theme)
        print(f"[tui_parity_gate] CAPTURE: recorded {len(jack_snaps)} step(s) from {jack} "
              f"at {cols}x{rows} -> {record}")
        return 0

    if outdir:
        sides = [("jack", (jack_snaps, jack_exited, jack_raw))]
        if ref_raw is not None:
            sides.insert(0, ("reference", (ref_snaps, ref_exited, ref_raw)))
        for name, (snaps, exited, raw) in sides:
            d = os.path.join(outdir, name)
            os.makedirs(d, exist_ok=True)
            open(os.path.join(d, "raw.ansi"), "wb").write(raw)
            for label, g in snaps:
                fn = re.sub(r"[^A-Za-z0-9]+", "-", label).strip("-")
                open(os.path.join(d, f"{fn}.txt"), "w").write("\n".join(g.split("\n")))
            print(f"[tui_parity_gate] {name}: {len(raw)} bytes, steps={[s[0] for s in snaps]}, "
                  f"exited={exited} -> {d}")

    problems = diff_steps(ref_snaps, jack_snaps, ref_exited, jack_exited, trace=True)
    if problems:
        print("TUI PARITY: FAIL", file=sys.stderr)
        for p in problems:
            print(f"  {p}", file=sys.stderr)
        return 1
    print("TUI PARITY: PASS — every step's rendered grid matches after normalisation.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
