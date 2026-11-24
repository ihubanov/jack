# Notice presentation

How a `UiEvent::Notice` reaches the interactive pane (#685).

## The problem this pins

Every `UiEvent::Notice` used to be appended as a full transcript line, verbatim:
`[note] <message>`. In a busy session those rows outnumbered the conversation, because the
sources are things that happen *beside* the work rather than in it:

| Source | What it says |
| --- | --- |
| a monitor | armed, each poll window, its exit |
| a background sub-agent | start, finish, failure |
| a model call | each retry attempt |
| held prompts / system | bounds, pauses, stopping |

Many carried a full filesystem path (a monitor's log file) or a long internal id
(`todo-0a0fdec4…`, a session uuid). Rendered identically to the answer, they read as output the
model produced — which is why the operator asked whether they were meant to be there at all.

## The contract

A notice is a report **about** the session, never part of the answer. It is therefore:

1. **Secondary.** One row, drawn in `Token::DimDetail`. It never uses a speaker token, so it can
   never be mistaken for Jack's words.
2. **Short.** `notice::shorten` drops the noise a path or an id adds:
   - an absolute or home-relative path with more than one segment → its last component
     (`/var/log/jack/monitor-1.log` → `monitor-1.log`);
   - a uuid in the 8-4-4-4-12 shape → `<id>`;
   - a single-segment path such as `/tmp` is left alone — shortening it to `tmp` would read as a
     bare word rather than as a path.

   The rewrite is per whitespace-delimited token, so prose is never touched.
3. **Grouped.** Repeats from one source collapse onto a single row: `[note] monitor tail the log: 7
   updates`. The source is recovered from the message's own leading form — only the two forms that
   actually repeat are recognised (`notice::source_key`):
   - a monitor's poll window, `[monitor "<desc>" output] …` → `monitor <desc>`;
   - a child's progress window, `[background subagent <id> ("<desc>") update]` → `subagent <id>`.

   Everything else keeps its own row, which is what the issue requires: a monitor's **exit**
   (`finished: …`), a child's **`completed`/`failed`** report, a `/model` switch, and an unlabelled
   one-off all return `None`. A heuristic by nature, with a benign failure mode — two notices that
   do not share a key are simply not grouped, which is exactly the pre-#685 behaviour for them.
4. **Never edited behind the operator.** A group is live only while its row is still the LAST
   transcript row *and* that row is still the one the renderer wrote. `splice_block` shifts rows
   when a tool run or reasoning block collapses, so the stored index alone is not evidence the
   row is still ours. A stale group starts a new row — the pre-#685 behaviour — rather than
   rewriting a stranger's line.

## The timing defect, and where it lives (findings first)

A report that arrives **during** a running turn must be visible then — not after the turn ends.
Surveyed in this tree (`crates/jack-cli/src/interactive.rs`, anchors as of this branch):

| # | What | Where |
| --- | --- | --- |
| 1 | the queue the dispatcher deposits into | `let (reports_inbox, relay_reports)` at `:965` |
| 2 | the pane-bound notice list | `let mut pending_child_notices` at `:2269` |
| 3 | its only producer: a report rendered line-by-line into that list | `pending_child_notices.extend` at `:2316` |
| 4 | the queue is drained **only after** the turn's requests complete | `for report in reports_inbox.drain()` at `:2304`, inside the post-turn branch that first asks if the operator is idle |
| 5 | the list is emitted to the pane **only after** the turn | `for line in pending_child_notices.drain(..)` at `:3139` |

Anchors are line numbers in `interactive.rs` as of this branch, and they are the weakest part of
this page: a rebase onto a moved `main` shifted every one of them once already, which is how the
first draft came to cite a `/help` table and a `TeamInbox` constructor as the drain sites. Each
row's code is therefore given verbatim beside the number — **match on the code, not the line.**

So the pane copy of anything the lead's turn learns about is structurally post-turn: a monitor that
reports a second into a 40-second turn becomes a row 39 seconds late. That is the whole defect —
not a missing refresh, but two `drain` sites that both sit on the far side of `TurnFinished`.

**The fix keeps delivery identical and adds a READ.** `NotificationChannel::newest_headline`
(`crates/jack-core/src/agent.rs`) returns the newest queued report's header **without taking it**,
built from the typed fields rather than by folding the body — the caller runs on the 100 ms tick
and a monitor window's body is bounded only by the evidence budget (#564), so folding it ten times
a second to paint one row would copy the whole window for a line it discards. `drain` remains the
only consumer, so the fold the model receives, and the moment it receives it, are unchanged.

The renderer side is `TuiUi::set_live_notice` (`crates/jack-tui/src/tui.rs`): the shortened text
joins the **status row**, dimmed, ahead of the spinner, and gated on `working.is_some()` so no idle
frame changes. `TurnFinished` clears it as the report becomes an ordinary pane row.

## What is deliberately NOT changed

This is presentation only. The event is untouched:

- the **model-facing** notice text is the same bytes, because redaction happens in the renderer
  and never in the emitter;
- **headless** (`headless.rs:281`) still prints `[note] <message>` verbatim — `-p` output is a
  contract, not a view;
- **stream-json** does not carry notices at all, so it is unaffected by construction.

`notice::shorten` and `notice::source_key` are pure functions in
`crates/jack-tui/src/notice.rs` precisely so these rules are testable without a terminal.

## Evidence

| Claim | Gate |
| --- | --- |
| paths and uuids are removed; prose is untouched | `notice::tests::*` (`crates/jack-tui/src/notice.rs`) |
| one source's repeats share a key, two monitors do not | `notice::tests::repeats_from_one_source_share_a_key`, `two_monitors_are_distinct_sources` |
| headless output is unchanged | **no test asserts this directly.** The claim is structural: `git diff --stat origin/main...HEAD -- crates/jack-tui/src/headless.rs` is empty, so this branch never touches the `-p` writer, and `headless.rs:281` still writes `[note] {message}` verbatim |
