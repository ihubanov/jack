# TUI implementation plan — register for `docs/TUI_ARCHITECTURE_SPEC.md`

Companion to `docs/harness-implementation-plan.md` (the `H-` series). This file is the **register**
for the terminal UI: one `T-` row per unit of work, so nothing is lost between sessions. SAGE holds
the live card for each row (`idempotency_key` = the row id); this file is the durable index.

Status vocabulary, same as the `H-` series:

| status | meaning |
|---|---|
| `ABSENT` | nothing in the tree does this |
| `PARTIAL` | something does part of it; the row names which part is missing |
| `PRESENT` | implemented, not yet gated |
| `GATED` | green on an MR pipeline — **deliberately not `DONE`** |
| `DONE` | green on **main** *and* demonstrated by execution |

Progress is reported as four counts (ABSENT / PARTIAL / PRESENT+GATED / DONE), never a percentage.

---

## 0. The ruling this spec unblocks

Most of the absences below are not oversights. They were **deliberate**, and the reason is written
into the source. `crates/jack-tui/src/keymap.rs:17-20`:

> **Held — not observed** (§6 does not pin them): `Ctrl-C` interrupt and a quit key. `#77`'s title
> names them, but no observation established their binding, so they are **not invented** here.

There are 27 such omissions across the crates. The clean-room rule — observe the reference by
execution, never invent — was applied correctly and produced a TUI that cannot be driven: no caret
model, no input history, no paste handling, no multiline, no interrupt, no slash dispatch. Three of
those surfaced as #211/#212/#213 within minutes of the first real use.

**`docs/TUI_ARCHITECTURE_SPEC.md` removes that blocker.** It is an operator-authored specification,
so every behaviour in it is **specified**, not unobserved. A row below may no longer be declined for
want of an observation; it is declined only if the spec does not call for it.

Two limits still stand:

1. **The spec is a behaviour contract, not an implementation.** It describes a React/Ink tree; Jack
   is Rust over ratatui/crossterm. Adopt the *mechanism and the observable behaviour* — one turn at a
   time, streaming folded into state, clip-to-whole-lines, action-table keybindings — and not the
   component model. A row is satisfied when Jack behaves as specified, not when it mirrors the shape
   of the pseudo-code. The spec says as much in its own header.
2. **Provenance changes class, and must say so.** A behaviour implemented from this spec is
   `operator-specified`, not `observed`. It must not be filed under a provenance row that claims an
   execution of the reference. Where a spec behaviour contradicts a recorded observation, the
   observation wins and the row says so.

---

## 1. Rendering model, startup and theme (spec §1)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-01 | Alternate-screen takeover; raw mode entered on start and restored on exit, including on signal | `PRESENT` | `crates/jack-cli/src/interactive.rs:133-151` + `Drop` at `:155`; signal handler at `:128` |
| T-02 | Semantic colours resolved through a theme rather than literal ANSI at call sites | `PRESENT` | a theme exists; audit every `Color::` literal in `jack-tui` and route it through the theme |
| T-03 | Full repaint of a known-blank surface before the first frame | `PRESENT` | `tui.rs:109` `terminal.clear()` — fixed the #132 interleaving |
| T-04 | An initial frame is painted before any event, so a fresh session is never a blank terminal | `PRESENT` | `tui.rs:130` `ui.draw()` |
| T-05 | Process stays alive exactly as long as the UI is mounted; a clean unmount ends it | `PARTIAL` | no single mount/exit owner; interacts with T-39/T-40 |

## 2. The turn loop (spec §2)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-06 | **One turn at a time**: a second submission while streaming is refused, not queued | `PRESENT` | the driver loop's `select!` reads input only to *interrupt* while a turn runs and drops a `Submit` — "Other input while a turn runs is ignored (no queueing yet)" (`crates/jack-cli/src/interactive.rs:664-667`); spec §2.2 |
| T-07 | Committed transcript vs in-flight state kept separate, flushed on message stop | `PARTIAL` | `assistant_buf`/`assistant_start` (`tui.rs:86-93`) do this for text, and `thinking_buf`/`thinking_start` for reasoning (T-24); tool calls have no in-flight tier |
| T-08 | **Every turn carries a cancel handle**; the UI loop keeps reading while the request is in flight | `PRESENT` | **#212.** The turn runs on its OWN thread (`std::thread::spawn` + `run_with`) while the driver `select!`s over done/streamed/input; a cancel drops the receiver, and a cancelled turn is committed as `[turn cancelled by the user]` (`crates/jack-cli/src/interactive.rs:56,637-671,691-716`) |
| T-09 | Per-turn metrics: elapsed, output tokens, tokens/sec, time to first token | `PRESENT` | status line shows some of this; TTFT absent |

## 3. Input capture — the composer (spec §3)

**This block is the operator's usability bar.** Every row is a defect he hit by hand.

| id | row | status | evidence / gap |
|---|---|---|---|
| T-10 | A **caret model** over the composer: insert, delete back/forward, word motions, line motions, kill-to-line-start/end | `PRESENT` | implemented in `crates/jack-tui/src/composer.rs` (pure; insert-at-caret, delete back/forward, word/line motions) and **wired** in `spawn_key_reader`: `Char` inserts *at* the caret, `Backspace`/`Delete` remove before/at it, `Left`/`Right`/`Ctrl-Left`/`Ctrl-Right` move it. The caret reaches the renderer via `TuiUi::set_composer_caret` (`tui.rs`), which the draw parks the terminal cursor at. Was **the cursor bug**: `composer_cursor` was written only by `click_composer`, so the caret never advanced as you typed. `Home`/`End` move the caret while editing but scroll only while the composer is empty (as `Up`/`Down` do). Covered by unit tests (`tui::tests::set_composer_caret_places_the_caret_mid_text`, `composer::tests::*`); #530 wires kill-to-line-start on `Ctrl-U` (`composer::tests::kill_to_line_start_removes_only_the_current_lines_prefix`, `tui_pty.rs::gate86_ctrl_u_clears_to_the_line_start_only`), while the readline partner kill-to-line-END stays unwired because `Ctrl-K` stops the background sub-agents (#371) |
| T-11 | Multiline composer; Enter submits a single logical line, an explicit modifier inserts a newline | `GATED` | `Composer` holds `\n` (insert-newline, `line_col`, `line_count`); the key reader inserts a newline on `shift+Enter` or a trailing `\`+Enter and otherwise submits the whole buffer (`crates/jack-tui/src/composer.rs`, `crates/jack-cli/src/interactive.rs`); the renderer draws one row per physical line and parks the caret on its line (`crates/jack-tui/src/tui.rs`). Gate: `tui_pty.rs::gate27_a_multiline_composer_submits_lines_separately`. **Non-coverage:** the `shift+Enter` path needs keyboard enhancement (a legacy pty sends plain `\r`) |
| T-12 | Input history on Up/Down over previously submitted prompts | `GATED` | a bounded history on `Composer` (`remember` / `history_prev` / `history_next`, `crates/jack-tui/src/composer.rs`); the key reader records each submit and maps the bare arrows to it **while the composer is non-empty** (`crates/jack-cli/src/interactive.rs`). The classifier is the operator's #215 rule — empty composer = scroll (reading), non-empty = history (editing) — which keeps T-17/`gate16`'s wheel path. Gate: `tui_pty.rs::gate33_input_history_recalls_a_submitted_prompt`. **Spec amended** (architect ruling 1, 2026-10-23): `docs/TUI_ARCHITECTURE_SPEC.md` §3.3, §3.5 and the §10 default map now describe this shipped classifier — #215 is the spec of record, and the doc was the stale side. **Non-coverage:** multiline line-caret motion is out of scope, so Up/Down on a **multiline** draft are line-gated no-ops. |
| T-13 | History navigation suppressed while a multi-item suggestion dropdown is open | `PRESENT` | with the dropdown open Up/Down move its selection and never scroll/history; the dropdown owns Up/Down/Enter/Esc "ONLY while it is open" (`crates/jack-cli/src/interactive.rs:500-520,1133-1148`) |
| T-14 | **Bracketed paste** enabled; paste distinguished from typing | `GATED` | `Screen::enter` emits `EnableBracketedPaste` (and `Drop` the disable), so a paste arrives as one `Event::Paste` — distinct from `Event::Key`; the reader inserts it at the caret as a single edit (`Composer::insert_str`). `crates/jack-cli/src/interactive.rs`, `crates/jack-tui/src/composer.rs`. Gate: `tui_pty.rs::gate32_bracketed_paste_lands_in_the_composer`. **Non-coverage:** the paste is inlined, not stored out of band behind a placeholder (T-15) |
| T-15 | A large paste is stored out of band and shown as a compact placeholder, expanded only when the request is built | `GATED` | a session-local paste store lives in the key reader (`crates/jack-cli/src/interactive.rs`); a multi-line or >200-char paste (`PASTE_INLINE_MAX_CHARS`) is kept out of the buffer and the composer shows `[pasted #<id>, <N> lines] `; on submit `expand_pastes` restores each blob into the request while history keeps the placeholder, and a dangling id is left verbatim. Small/single-line pastes stay inline (T-14). Gate: `tui_pty.rs::gate34_a_large_paste_is_shown_as_a_placeholder_and_expanded_on_submit` |
| T-16 | Double-Esc clears the composer and pushes the cleared text into history | `GATED` | a single Esc handler in the key reader owns every Esc path, so the double-press detector sees both presses (the keymap arm AND the fall-through arm call it); `Esc` `Esc` within `ESC_CLEAR_WINDOW` (500 ms) on a non-empty, idle composer `clear()`s and `remember()`s the text, leaving the composer empty. The dropdown keeps precedence (a first Esc only dismisses it) and a single Esc while streaming still interrupts (§9.5/gate21). `crates/jack-cli/src/interactive.rs`. Gate: `tui_pty.rs::gate35_double_esc_clears_the_composer_into_history`. **Non-coverage:** the exact timing width of "quickly" is not exercised (presses are sent well inside the window), and interrupt-during-stream is only what gate21 already pins |
| T-17 | **Mouse reporting OFF by default**; keyboard scrollback (PgUp/PgDn, shift+arrows) instead of the wheel | `GATED` | `Screen::enter` no longer writes `\x1b[?1000h\x1b[?1006h` (the restore is just `\x1b[?1049l\x1b[?25h`). Graded by `crates/jack-cli/tests/tui_pty.rs::gate17_emits_no_mouse_mode_by_default` (asserts neither `?1000h` nor `?1006h` is emitted) and `::gate16_keyboard_scrollback_scrolls_the_transcript`; both grade the shipped binary's scrollback path. Scrollback is KEYS: shift+arrows / PgUp/PgDn, and Up/Down/Home/End while the composer is empty |

## 4. Streaming and incremental render (spec §4)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-18 | Streaming text clipped to its last complete line so the tail does not re-wrap mid-word | `GATED` | the in-flight assistant buffer is rendered through `clip_streaming_tail` (`crates/jack-tui/src/tui.rs`): while a delta is in flight `rerender_assistant` draws only up to the last `\n`, so the partial final line is hidden and a word crossing the pane width cannot re-wrap the wrapped tail; on `AssistantTextDone` the whole buffer is drawn **unclipped** (`render_assistant(false)`) so the committed transcript keeps every line. A single line with **no** interior newline yet is returned whole — there is no complete line to clip against, and hiding it would blank a short reply (#229). Gate: `tui_pty.rs::gate36_streaming_tail_is_clipped_to_its_last_complete_line`. **Non-coverage:** only the tail *after the last newline* is hidden; a single logical line with no interior newline (a one-paragraph answer) still grows and wraps live — the spec's `clipToLastNewline` mechanism (§4.2) is adopted as-is, not extended to per-visual-row clipping. Delta **batching** is T-19, a separate row. |
| T-19 | Rapid deltas batched into one state update within a short window | `GATED` | `coalesce_stream_events` (`crates/jack-tui/src/stream_batch.rs`) merges each run of consecutive `AssistantTextDelta`s for the same turn, flushing on any other event; the interactive drain (`crates/jack-cli/src/interactive.rs`) collects the burst already sitting on the per-turn channel and emits the merged events, so a fast stream costs **one** state update per burst. The "short window" IS the burst already queued when the loop drains — a slow stream (one delta at a time, e.g. gate24's 300 ms stream) is unchanged, so no latency is added. Proven by unit tests (`stream_batch::tests`, seven cases). **Non-coverage:** the redraw COUNT is not observable through a pty (ratatui diff-renders only changed cells; a byte/timing metric would be confounded, #209), so no pty gate is added — the rewired drain path is exercised by the existing streaming gate `tui_pty.rs::gate24`. |
| T-20 | Transcript render cost tracks the **viewport**, not the history | `GATED` | `TuiUi::draw` no longer hands the whole `transcript` to `Paragraph::wrap`; a per-line wrapped-height cache (`TuiUi::line_heights`, keyed by a `transcript_version` bumped on every edit + the pane width) is rebuilt only on a content or width change, and `viewport_window` returns the logical-line slice for the tail-anchored, scroll-back offset (#200) — the measured prefix becomes the paragraph's own `scroll`, so the frame is unchanged for a slice the size of the pane. Unit tests `tui::tests::{viewport_window_*, wrapped_height_*}` (pure) + the pre-existing end-to-end `::an_over_tall_transcript_scrolls_to_its_tail` (#186). **Non-coverage:** the redraw *count* is not pty-observable (#209), so no new pty gate; the scroll gates (`tui_pty.rs::gate16`) exercise the windowed path unchanged |
| T-21 | A progress tick from the same tool **replaces** its previous row rather than appending | `PRESENT` | the upsert path exists |
| T-22 | Committed rows are not re-rendered on every token; only the streaming tail is always-dirty | `PARTIAL` | the **measured per-row cache** this row named as T-20's prerequisite now exists (`TuiUi::line_heights`, rebuilt only on a `transcript_version`/width change — landed with T-20). Still open: whether committed rows are re-*rendered* on every token is a ratatui-frame property, not yet tracked; the streaming tail is not specially marked dirty |
| T-56 | The interactive launch **forwards** each streamed text delta and the tool-call lifecycle to the renderer **as it arrives** — the reply streams, rather than being replayed whole at the turn's end | `GATED` | **#229.** `interactive.rs` `emit_messages` replayed the finished turn (its own comment said streaming was "not covered"); now `Agent::run_with` drives a `TurnObserver` and the launch drains it live, skipping the replay. Gate: `tui_pty.rs` gate24 — a scripted SSE provider, deltas 300 ms apart |

## 5. Message rendering (spec §5)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-23 | Per-kind dispatcher: user text, assistant text, thinking, tool use, tool result, plan, notice | `PRESENT` | Every kind now has its own renderer: user text (`USER_PREFIX`), assistant markdown (`render_assistant`), thinking (T-24 `render_thinking`), notices (`[note]`/`[error]`), and tool calls/results through `crate::tool_render` — a **pure** per-kind dispatcher (`ToolKind::from_name`, `call_header`, `result_rows`) that both the ratatui transcript (`TuiUi::push_tool_rows`, mapping `Tone`→palette) and the headless text sink (`headless_summary`) run. `Bash` → command + raw output; `Read` → gutter-stripped content + `read N of M lines`; `Edit`/`Write` → structured-patch diff + `edited`/`created`/`updated`; `Grep` → match summary + lines; `Glob` → count + paths; `WebFetch` → status + body; `ExitPlanMode` → approval; **`TodoWrite` (the plan kind) → `[x]`/`[~]`/`[ ]` checklist**, never its JSON envelope; an unclassified tool keeps the generic capped block. Gate `tui_pty.rs::gate52_tool_results_render_per_kind` drives a `TodoWrite` then `Bash` turn through the shipped binary and asserts the two kinds draw distinct rows; pure-seam tests are `tool_render::tests` and `headless::tests::headless_text_dispatches_tool_results_by_kind`. **Non-coverage:** no `UiEvent::Plan` exists (a plan reaches the transcript via `TodoWrite`/`ExitPlanMode`); `Task`/`WebSearch` keep the generic block; tones are graded at the seam, not a pty grid. Provenance `docs/provenance/tui/T-23-per-kind-dispatcher.md`. |
| T-24 | Thinking rendered dimmed and collapsible | `GATED` | `UiEvent::ThinkingDelta { turn, text }` / `ThinkingDone { turn }` (`crates/jack-tui/src/lib.rs`) are rendered by `TuiUi::render_thinking` — reasoning streams in place (the #189 model) dimmed through `Token::DimDetail`, one row per physical line, and `Ctrl-R` (`Key::CTRL_R` → `ComposerKey::ToggleThinking`, `crates/jack-tui/src/keymap.rs`; the key reader calls `TuiUi::toggle_thinking`) collapses each block to one `N lines hidden` row and expands it again. Committed blocks keep their transcript row range (`ThinkingBlock`), so a toggle after the answer started splices the rows in place rather than appending; `seal_thinking_block` anchors the answer below the reasoning. The producer half is on main (!545, merged `b0da0376`): `jack_core::TurnObserver::thinking_delta/thinking_done` + the provider's `Event::ThinkingDelta`, and `LiveObserver` (`crates/jack-cli/src/interactive.rs`) forwards them to the renderer. Gate: `tui_pty.rs::gate48_thinking_streams_above_the_answer_and_ctrl_r_collapses_it` — the mock gateway streams a `thinking` block before the text block, and the gate asserts the reasoning rows render in arrival order above the answer and that `Ctrl-R` collapses them to `2 lines hidden` and restores them exactly once. The dim colour is graded at the renderer seam by `tui::tests::thinking_renders_dimmed_and_can_be_collapsed` (reads the rendered glyph colour and row text) and `::the_answer_is_drawn_below_the_committed_thinking_block`; the key→action pin is `keymap::tests::ctrl_r_toggles_the_thinking_block`. **Non-coverage:** thinking is display-only — no `ContentBlock::Thinking`, never echoed to the model (`signature_delta` stays unmodeled); `-p` output (`headless`) ignores reasoning entirely; the T-19 coalescer batches assistant text only, so a burst of thinking deltas is N state updates. |
| T-25 | Tool results truncated with a `+N lines` footer | `PRESENT` | `tool_render::raw_block` (moved from `tui.rs::push_tool_result` by T-23) caps at `CAP=12` lines and appends `… +N lines`; MR !308 on main. Verified by driving the main binary in a pty: a 30-line `Read` rendered 12 lines + `… +19 lines` |
| T-26 | Live assistant text rendered by a streaming variant, committed on message stop | `PRESENT` | `rerender_assistant`, `tui.rs:244-253` |

## 6. Markdown, highlighting and diffs (spec §6)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-27 | Markdown: headings, lists, block quotes, inline code, links, tables | `PRESENT` | `render_markdown` (`crates/jack-tui/src/tui.rs`) renders every §6.1 token: ATX headings (**bold + underline**), `-`/`*` and ordered lists (bullet / number glyphs), `>` block quotes, GFM pipe tables, and inline `**bold**` / `` `code` `` / `[label](url)` (`inline_spans`; a link's URL is appended dim when it differs from the label). The row was stale-`PARTIAL` — lists, quotes and inline code had all landed in #189. Verified by unit tests `tui::tests::markdown_links_render_their_label_and_url` + `::markdown_headings_are_bold_and_underlined`. **Non-coverage:** reference-style links, nested/indented lists, and italics (`*x*`/`_x_`) are not tokenised |
| T-28 | Fast-path that skips the lexer for plain text | `PRESENT` | `has_markdown_syntax` (`crates/jack-tui/src/tui.rs`) gates an early return in `render_markdown_cached` for marker-free text — an **over-inclusive** guard (a false *yes* only forgoes the fast path) that reuses the renderer's own block predicates, so the two cannot drift. Unit test `tui::tests::markdown_fast_path_skips_the_lexer_for_plain_text` (truth table + plain-text round-trip + a `##` heading still takes the general path). **Non-coverage:** not pty-asserted — the speed-up is not observable (ratatui diff-renders; #209); the sibling token cache is T-29 |
| T-29 | Parsed tokens cached by source string so an unchanged block is not re-lexed during streaming | `GATED` | `MarkdownCache` (`crates/jack-tui/src/tui.rs`) keys a block's rendered `Line`s by kind + fence language + source string; `render_markdown_cached` is what `TuiUi::render_assistant` calls, so a streaming delta re-parses only the block that changed while the unchanged prefix is cloned from the cache. A **fence** (body joined) and a **table** (rows joined — widths are measured across the block) are cached whole; every other line is its own block. Bounded by `MARKDOWN_CACHE_CAP` and emptied by `set_theme` (highlighted spans carry resolved colours). `render_markdown` keeps a throwaway cache, so standalone callers are unchanged. Tests: `tui::tests::{markdown_blocks_are_cached_by_source_string_while_streaming, cached_markdown_renders_identically_to_a_cold_render, markdown_cache_is_bounded, a_streaming_delta_reuses_cached_blocks, changing_the_theme_invalidates_cached_markdown}`. **Non-coverage:** the speed-up is not pty-observable (ratatui diff-renders only changed cells; a byte/timing metric is confounded, #209) — the hit/miss counters are test-only instrumentation, and no latency number is claimed |
| T-30 | Fenced code blocks syntax-highlighted against the active theme | `PRESENT` | a `crates/jack-tui/src/highlight.rs` line-lexer emits `Kind` runs (comment/string/keyword/number) that `render_markdown` maps to `Token::Code*` through `theme.resolve` (`code_line`, `tui.rs`); unit-tested (`highlight::tests::*`, `tui::tests::a_fenced_code_body_is_highlighted_against_the_active_theme`). **Non-coverage:** multi-line block comments, raw strings, and the spec §6.2 scroll/truncate container are absent; not pty-asserted (#209) |
| T-31 | Diffs rendered with added/removed lines painted | `PRESENT` | `TuiUi::push_diff_line` paints `+`=green, `-`=red, `\ No newline`=dim, and `render_patch` renders a tool result's `structuredPatch` hunks into the transcript (`crates/jack-tui/src/tui.rs:650,664`, #74); covered by `tui::tests::edit_result_renders_a_diff_view`. The row was stale-`ABSENT` (the register's "needed by T-34" note predates #74 landing). **Non-coverage:** the *dialog's* edit-approval preview (T-36) still shows the plain summary, not the diff |

## 7. Status, spinner, statusline (spec §7)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-32 | Spinner with a verb chosen **once per turn**, plus elapsed / tokens / tokens-per-second | `PRESENT` | spinner and some counters exist. The acceptance grid is witnessed in-tree: `tui::tests::status_row_is_idle_then_working_then_the_stop_label` (`crates/jack-tui/src/tui.rs:2623` @ `fbbb9593`, comment `:2618` "grid 1/idle") drives the working row through `Row::working` (`:1351`) and asserts the `40 tok` cell; the rate cell is `format!(" · {tps:.1} tok/s")` (`crates/jack-tui/src/status.rs:344`) asserted by the joined-row test (`:535`). Verb **stability** is now witnessed for the tool-call case (#437): `tui::tests::a_foreground_command_keeps_the_clock_and_names_the_command` asserts the verb stays `Running…` across several ticks of one in-flight call (it reverts to the turn's verb only on `ToolCallFinished`), and `status::tests::a_running_tool_call_renames_the_verb_and_keeps_it_stable` asserts two redraws of one call are byte-identical. The state-first rule (a running call outranks the per-turn verb) is in `docs/TUI_ARCHITECTURE_SPEC.md` §7.1. Still unverified: a live-turn pty assertion |
| T-33 | A terse idle status line when no turn is running | `PRESENT` | `status.rs` is 32 lines and stopped drawing the slash hint because dispatch is absent. The idle and two-theme acceptance grids are witnessed in-tree: the idle arm of `tui::tests::status_row_is_idle_then_working_then_the_stop_label` (`crates/jack-tui/src/tui.rs:2623` @ `fbbb9593`) draws `Row::idle` (`:1353`, keymap hints, no verb); `tui::tests::the_same_row_renders_under_two_themes` (`:2674`, comment `:2671` "grid 3") renders one row under two themes with per-span `theme.resolve` and asserts the renders differ exactly on the overridden tokens (`:2702-:2709`). No live-turn pty assertion |
| T-34 | A structured **statusline payload** handed to a user-supplied formatter | `PRESENT` | spec §7.2. Cross-check the field list against the `statusline-setup` sub-agent row `P-28`, which documents the same schema — the two must agree (field list reconciled in `docs/spec/tui/statusline.md`, shared with `P-28`) |

## 8. Permission prompts (spec §8)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-35 | A bridge that decides allow / deny / ask before a tool runs, awaiting the user's answer | `PRESENT` | `jack-perm` + `permission_dialog.rs` |
| T-36 | Per-tool preview: a diff for an edit, the command for a shell call, the URL for a fetch, the plan for a plan exit | `PRESENT` | **the edit preview renders a diff** — an `Edit` (a replacement in an existing file) shows the replaced lines marked `-` and the replacement marked `+`, the same idiom as the `Edit` tool's `structuredPatch` (#74) and the transcript diff; the `Write` (new-file) numbered preview and the `Bash` command preview are unchanged, and the generic body renders a fetch's `url`. **Operator-specified** (spec §8.1): the §5 capture drove a `Write`, so an edit was never observed — only the preview is added; the title/question stay as observed. `crates/jack-tui/src/permission_dialog.rs`; test `permission_dialog::tests::edit_dialog_previews_the_change_as_a_diff`. **The plan-exit preview now exists** (#263, T-43): the registered `ExitPlanMode` ask renders the call's own `input.plan` (Jack has no plan file, so the plan travels on the request) instead of falling through to the generic JSON-escaped body — and this is the **contract** (architect ruling 2, 2026-10-23): the row reads `input.plan`, which `ExitPlanMode` does **not** declare — it arrives only through `additionalProperties: {}`. The unvalidated read is accepted; `plan` is deliberately **not** pinned into the schema, which mirrors the observed reference. When `plan` is absent or not a string, the preview falls back to the request's `reason`; the core fixture carries no authority, so no code site spells the key and a rename would not fail to compile; the preview is capped with an explicit `… N more lines` marker because the overlay clips rather than scrolls, and the approve answer is a plain allow (no allow-always rule). Tests `permission_dialog::tests::plan_exit_dialog_*`; pty gates 49–51 assert at the filesystem that an approved plan unlocks the same `Write`, while a dismissed dialog or model prose claiming approval does not (they require the `ExitPlanMode` registration on main; a gate that reports `BLOCKED (#244)` passes without reaching its assert, so evidence is a trace showing the assert executed). The live key loop #75 asked about is wired (#247). **Non-coverage:** no capture exists for a plan-exit dialog, so its strings are Jack's own voice; lines past the cap are not surfaced anywhere until T-39 pins/scrolls the preview |
| T-37 | Options: Yes · Yes-and-don't-ask-again (writes a rule) · No with optional feedback returned to the model as the tool result | `PARTIAL` | confirm/cancel/amend/allow-always observed; the feedback path is absent |
| T-38 | Ctrl-C **on an open dialog** answers *no* rather than killing the app | `GATED` | one keymap owns it: `dialog_key` maps `Ctrl-C` → `DialogKey::Cancel` (`crates/jack-tui/src/keymap.rs`), which `apply_dialog_key` resolves to a deny and the rewind picker to `RewindChoice::Cancel`; the live workspace-trust loop (`crates/jack-cli/src/interactive.rs`) treats a control-modified `c` as the `Esc`/refuse path (spec §8.1). Gate: `tui_pty.rs::gate53_ctrl_c_on_an_open_dialog_answers_no`. **Non-coverage:** the §8 permission dialog has no live key loop yet (#75); `Ctrl-D`/`Ctrl-Q` stay non-dialog bindings |
| T-39 | The prompt is an overlay above the input line; a long preview is pinned so the options stay on screen | `PARTIAL` | overlay exists; no sticky region |

## 9. Modes, interrupts, exit (spec §9)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-40 | Permission modes cycled by shift+Tab, shown in the composer's indicator | `GATED` | `Key::ShiftTab` resolves to `ComposerKey::CycleMode` (`crates/jack-tui/src/keymap.rs`) and the key reader flips the shared `bypass` flag (`crates/jack-cli/src/interactive.rs`), so the flag reaches the **engine** as well as the badge (`TuiUi::set_permission_mode`, `crates/jack-tui/src/tui.rs`) — the indicator names the mode actually in force, never a relabelled dead key. The cycle moves between `default` and `bypass` — **the accepted contract** (architect ruling 3, 2026-10-23), not a subset: those are the two modes with engine meaning today. Gate: `tui_pty.rs::gate43_shift_tab_cycles_the_permission_mode_and_the_cycle_gates_a_tool` (indicator starts `default`; `JACK_PERM_DENY` refuses a Bash call under it; `shift+tab` opens the T-41 opt-in; confirming flips the badge to `bypass`; the same call now runs). **Not a gap:** `acceptEdits`/`plan`/`dontAsk` are deliberately unbound — they are not wired to the engine, so binding them would only relabel a mode with no effect (the #145/T-50 dead-key class); full mode enforcement is #75's |
| T-41 | Entering the most permissive mode requires a one-time confirmation dialog | `GATED` | A `shift+tab` that would **enter** `bypassPermissions` opens a confirmation dialog first and the mode does not flip until the human confirms; a cancel (Esc, or the "keep asking" option) leaves the session exactly as it was, `Ctrl-C` answers **no** (the T-38 rule), and an accepted opt-in is remembered for the session so later entries step straight in. A `--permission-mode bypassPermissions` launch is an explicit opt-in and starts confirmed. Gate: `tui_pty.rs::gate44_entering_bypass_requires_a_one_time_confirmation` (cancel keeps the engine gated; confirm flips it; a second entry never re-prompts), plus `permission_dialog`/`tui` unit tests. Provenance: `docs/provenance/tui/T-41-permissive-confirm.md`. **Non-coverage:** the reference never produced this dialog in any capture, so every user-facing string is Jack's own voice; `acceptEdits`/`plan`/`dontAsk` have no interactive entry to confirm |
| T-42 | A `!` prefix runs the line as a shell command in the session, with the composer's colour changing to signal it | `GATED` | **§9.2.** Execution (merged earlier): the `Submit` arm intercepts `text.trim_start().strip_prefix('!')` and runs the body through `run_shell`, echoing the line as a `UserTurn` and the output as one `Notice` per line — Jack answers locally, so the model never sees it (`crates/jack-cli/src/interactive.rs`). The **colour signal** is `composer_prompt_color` (`crates/jack-tui/src/tui.rs`): the composer prompt `❯` is Green for an ordinary prompt and Yellow in shell mode, using the SAME trim-then-prefix test as the dispatcher so the colour can never advertise a mode the submission would not take. The glyph stays `❯` (the M5 liveness needle / #132 assertions read it). Gate: `tui_pty.rs::gate38_a_bang_prefix_runs_a_shell_command_in_the_session_and_never_reaches_the_provider`; unit test `tui::tests::shell_mode_paints_the_composer_prompt_yellow` reads the rendered cell. **Non-coverage:** the mode is derived from the line's prefix on every frame — there is no sticky shell state to leave, so §9.5's "step back out of a transient mode" is satisfied by clearing the line, not by a separate action; the shell's exit status is not surfaced (output only, matching the observed behaviour) |
| T-43 | Plan mode: read-only until a plan block is approved; plan and approval are dedicated rows | `ABSENT` | **DEFERRED — out of TUI v1 scope** (architect scope call, ruling 4, 2026-10-23). Depends on **plan-mode engine work**: a read-only-until-approved mode in the engine, which has no interactive surface yet. The mode is named in the `Agent` tool enum but has no interactive behaviour |
| T-44 | A key toggles a full-screen transcript scrollback view | `GATED` | `Ctrl-O` toggles the view (`crates/jack-tui/src/keymap.rs` `Key::CtrlO` → `ComposerKey::ToggleTranscript`; `TuiUi::toggle_transcript_screen`). While on, `TuiUi::draw` renders the transcript alone, filling the frame (prompt-screen header/composer/status hidden), driven by the same `scroll_back` offset, so `PgUp`/`PgDn` keep scrolling; a pending dialog/rewind overlay is still drawn over it. Gate: `tui_pty.rs::gate45_ctrl_o_toggles_the_full_screen_transcript_view`. **Non-coverage:** the toggle **key** is Jack's own — `docs/spec/tui/interactive.md` §6 pins only the observed bindings and §7 states the reference's `? for shortcuts` overlay was never opened, so the reference's exact key for this view is unobserved and not inferred |
| T-45 | **Esc while streaming aborts the in-flight turn** | `PRESENT` | **#212.** The key reader sends `Interrupt` on Esc only while `turn_active`; the driver breaks its `select!` on `Interrupt`, dropping the turn's receiver (`crates/jack-cli/src/interactive.rs:1055-1062,664-670`). Gate: `tui_pty.rs::gate21` |
| T-46 | **Ctrl-C double-press exits**; first press hints, second within ~800 ms unmounts. During a turn the first press interrupts | `PRESENT` | **#212.** `Ctrl-C` is the interrupt intent; the reader double-press-times it within `CTRL_C_EXIT_WINDOW` and sends `Quit` on the second (`crates/jack-cli/src/interactive.rs:1042-1053`). Gate: `tui_pty.rs::gate22` |
| T-47 | Ctrl-D on an empty composer exits | `PRESENT` | `Ctrl-D` sends `Quit` only when the composer is empty (`crates/jack-cli/src/interactive.rs:1064-1070`); gate: `tui_pty.rs::gate22` |

## 10. Keybindings (spec §10)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-48 | Keys resolve to **action ids** through a table, per context, not by hard-coded comparisons in components | `PARTIAL` | `jack_tui::Keymap` (`crates/jack-tui/src/keymap.rs`) is a data table — `composer` and `dialog` rows of `Key → action`, each with `parse`/`label`/bind/unbind — and both consumers dispatch through it: the key reader matches `ComposerKey` actions (`crates/jack-cli/src/interactive.rs`) and the dialogs resolve `DialogKey` through `TuiUi::keymap` (`crates/jack-tui/src/tui.rs`). Not yet PRESENT: plain `Tab` (menu completion), the edit/scroll cursors, and the mouse remain raw-key paths outside the table — they are not action-table rows |
| T-49 | User overrides merged over the defaults | `PRESENT` | A `keybindings` object in the layered settings (`composer`/`dialog` → action = key, `null` unbinds) is merged over the pinned defaults by `crates/jack-cli/src/keybindings.rs::resolve`, at the config spec's precedence (local → project → user); an unknown context/action/key is warned about and skipped, never fatal. The merged table dispatches composer actions (`crates/jack-cli/src/interactive.rs`), resolves dialog keys (`crates/jack-tui/src/tui.rs::apply_dialog_key`), and derives the footer (`Keymap::composer_hints`). Overrides move the KEY, not the behaviour: `Ctrl-D`'s empty-composer condition and `Ctrl-C`'s double-press are distinct actions (`ExitIfEmpty`, `InterruptExit`). Gate: `tui_pty.rs::gate46_user_keybinding_overrides_are_merged_over_defaults` (`ctrl+g` cycles the mode, `shift+tab` does not, footer shows `^X exit`). **Non-coverage:** the reference's own override file/schema was never observed (spec §7), so the JSON schema is Jack's own; `--settings`/`--setting-sources` still feed only `--dump-config` |
| T-50 | Footer hint strings derived from the same table, so the hints always match the live bindings | `PRESENT` | the idle status row derives its hint line from the **live** `Keymap::composer_hints()` (`crates/jack-tui/src/keymap.rs`), read from `TuiUi::keymap` at `crates/jack-tui/src/tui.rs` — so a rebound key is advertised under its new name, an unbound action's hint disappears, and a hint can never advertise a key that does nothing (the #145 defect class). Gate: `gate46` asserts `^X exit` follows a `ctrl+x` override. The row was stale-`ABSENT`: `status.rs` no longer hard-codes. |

## 11. Slash commands and autocomplete (spec §12)

| id | row | status | evidence / gap |
|---|---|---|---|
| T-51 | **`/word` is intercepted before the model ever sees it**; Jack answers for itself, including to say the command does not exist | `PRESENT` | **#213.** The `Submit` arm intercepts a leading `/word` before the model: `/help`,`/effort`,`/quit`,`/exit` are answered by Jack and any other `/word` is refused by name — never sent to the model (`crates/jack-cli/src/interactive.rs:535-581`). Gates: `tui_pty.rs::gate19` (unknown command refused) + `::gate23` (help tells the truth) |
| T-52 | A real command set with a fuzzy index over name and description | `PARTIAL` | **#213** ships a fuzzy index over a small set (`/help`,`/effort`,`/quit`,`/exit`) in `crates/jack-tui/src/slash_menu.rs`; the wider set is #134 |
| T-53 | One dropdown merging several suggestion sources: commands, file paths, server resources, sub-agent names | `PARTIAL` | the dropdown merged (`crates/jack-tui/src/tui.rs` + `slash_menu.rs`, MR !365, merged `3131eff`); **commands only** — paths, `@`, server resources and sub-agent names are later |
| T-54 | `@` or a path-like token completes file paths; Tab completes a directory prefix | `GATED` | `crates/jack-tui/src/path_complete.rs` (new): `path_token` detects an `@`/path-like **trailing** token (a lone `/word` stays a command), `path_matches` lists the cwd's entries (bounded, dirs suffixed `/`). `TuiUi::refresh_slash_menu` merges the two sources (commands win a real match, else paths); `TuiUi::slash_accept`/`slash_complete` replace only the trailing token, and `Tab` re-routes through `MenuKey::Complete` so a directory completion resolves against the session cwd (`TuiUi::set_cwd`, injected by the runner). Gate: `tui_pty.rs::gate37_path_token_opens_the_dropdown_and_tab_completes_a_directory`; unit tests `path_complete::tests` + `tui::tests::path_token_opens_the_dropdown_against_the_cwd`. **Non-coverage:** server resources and sub-agent names (§12) are later; `~` is not expanded; multi-match LCP extension and paths with spaces are not exercised |
| T-55 | Dropdown keys: Up/Down select, Tab completes, Enter accepts, Esc dismisses; Enter submits only when the dropdown is closed | `PRESENT` | Up/Down move the selection, Tab completes, Enter accepts (or submits when the completion was a no-op), Esc dismisses (`crates/jack-cli/src/interactive.rs:500-520,1020-1041,1075-1084`); gates `tui_pty.rs::gate25` (`/q`+Tab) and `::gate20` (`/quit` submits) |

---

## 12. Counts

**At filing:**

| ABSENT | PARTIAL | PRESENT | GATED / DONE |
|---|---|---|---|
| 33 | 15 | 6 | 2 |

**Re-derived at `cabf0983` (2026-10-23)** — counted from this register's own status cell (cell 3 of
each `T-` row) in this file at that sha, not inherited from the table below: `1 + 8 + 29 + 18 + 0 = 56`.

| ABSENT | PARTIAL | PRESENT | GATED / DONE |
|---|---|---|---|
| 1 | 8 | 29 | 18 |

The single `ABSENT` is **T-43**, which is `DEFERRED` in its evidence cell; no row is `DONE`.

**After the 2026-10-18 re-audit** (kept as history, not as the current census — the status column was
re-derived from the tree, not inherited — `#212`, `#213`, `!308`, `!330` and `!367` had all landed
since the filing edit):

| ABSENT | PARTIAL | PRESENT | GATED / DONE |
|---|---|---|---|
| 19 | 16 | 15 | 6 |

Rows moved off `ABSENT`: **T-06, T-08, T-13, T-45, T-46, T-47, T-51, T-55** → `PRESENT`; **T-11, T-14, T-15,
T-18** → `GATED`; **T-52, T-53** → `PARTIAL`; **T-25** `PARTIAL` → `PRESENT`. 56 rows. No row is `DONE`:
`DONE` needs green on **main** *and* a demonstration.

A later correction (2026-10-18) moved **T-31** and **T-50** `ABSENT` → `PRESENT`: both had already landed
(#74's diff view; the `keymap::composer_hints()` consumer) but were still listed absent — the
register-drift class. Recompute each row against the shipped code before trusting its status here.

## 13. Sequencing

Three rows gate the operator's ability to use Jack at all, and ship first, ahead of everything else
in this file:

1. **T-51** — intercept `/word` before the model. Until this lands, every slash command the model
   can name is a fabricated feature whose output looks correct.
2. **T-08 + T-45 + T-46** — move the request off the UI thread and give the turn a cancel handle, so
   Esc interrupts and Ctrl-C is not inert.
3. **T-10 + T-17** — the composer behaves as a text input should: the caret follows the text, and no
   mouse mode is emitted by default so the terminal keeps its own selection. These two ship in one
   MR (!330).

After that: the §3 composer block (T-11..T-16) as one body of work, then §4 streaming correctness
(T-18, T-19), then the §12 dropdown (T-52..T-55), then rendering polish (§6) and the remaining modes
(§9). T-20/T-22 are performance rows — they need a measurement showing the cost before the
complexity is worth it.
