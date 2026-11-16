# Spec: transcript scrollback — jump-to-live pill, frozen view during selection, copy on select

**Area:** `area::tui` · **Issue:** #343 · **Status:** Jack design, witnessed by real-pty gates
(no reference observation)
**Observed build:** — none. #343 is Jack's own surface: the issue records what the predecessor CLI is
*observable doing* (a centred `Jump to bottom (ctrl+End) ↓` pill, a still view while scrolled up,
copy-on-release) and #319 leaves the wording to Jack's own look, so every string on this page is
Jack's.
**Anchor:** every `path:line` below is declared at **`a37e8c30`**, the head whose tree is the landed
tree (`e59488c7^{tree}` = `a37e8c30^{tree}` = `cd3e09d8`).
**Witness:** `crates/jack-cli/tests/tui_pty.rs::{gate61_a_jump_to_live_pill_appears_for_output_while_scrolled_up,
gate62_output_during_a_selection_does_not_move_the_view,
gate63_a_completed_selection_copies_its_text_with_osc52}` — green at `a37e8c30` in pipeline p6955,
job 109073 `feature-tui` and job 109069 `msrv-floor`. The plain `test` job does **not** carry them:
it compiles `tests/tui_pty.rs` to zero tests (the target is `#![cfg(feature = "tui")]`).

> Clean-room note. This page states **Jack's** behaviour, not the reference's. No reference source
> was read and the reference was not run for these three axes; where the issue names a predecessor
> observable, that is the issue's wording, not an observation made in this repo.

---

## 1. Three behaviours, each with a negative arm

| Behaviour | Positive condition | Negative arm the gate also asserts |
|---|---|---|
| A centred **jump-to-live pill** announces new output | output arrives **while the view is scrolled up** → pill drawn; `ctrl+End` returns to the live tail and the pill disappears | a **scrolled view with no new output shows no pill** — the pill is not "you are scrolled", it is "there is something new" |
| **New output does not move the frame** while a mouse selection is held | the selected row is byte-identical before and after output arrives mid-drag, and the new text is not drawn into the pinned frame | the pill still rises (so the run really did receive new output) — the freeze is not measured against a quiet stream |
| A completed selection **copies as one logical line** via OSC 52 | release emits `ESC ] 52 ; c ; <base64> BEL` carrying the text with the screen's soft-wrap **removed**, and a `copied N chars` hint appears | the gate first asserts the token **actually soft-wrapped onto two rows** (`last > first`), so the join arm cannot pass vacuously |

## 2. The view model: an absolute offset, and "live" is `None`

`scroll_offset: Mutex<Option<usize>>` (`crates/jack-tui/src/tui.rs:465`) is the transcript pane's
**absolute** top wrapped-row offset. `None` means *follow the live tail*; `Some(row)` pins that row.
Absolute — not a distance from the tail — is the load-bearing choice: output arriving below a pinned
row extends the content and cannot pull the frame the user is reading or selecting (:2160-2162,
:2171-2185).

`tail = total_rows − view_rows` (`tail_bounds`, :854), so "at the bottom" is re-derived every frame.

## 3. The pill: armed by output, not by scrolling

State is two fields — `unseen: Mutex<bool>` (:467) and `seen_version: Mutex<u64>` (:470), compared
against `transcript_version: Mutex<u64>` (:350), which is bumped whenever the transcript changes.

**Arming** (:2186-2198), once per prompt-screen frame: if the transcript version moved since the last
frame **and** the view is currently pinned, set `unseen = true`. Output that arrives while the view is
**live** updates `seen_version` but does **not** arm the pill — so scrolling up afterwards shows no
pill. That is exactly the negative arm gate61 asserts.

**Drawing** (`pill_rect`, :907): the pill exists only when **all** of
`scroll_offset.is_some()`, `unseen == true`, a recorded pane rect exists, the pane is at least one
row tall, and the pane is wider than the label. It is drawn on the **bottom row of the transcript
pane, horizontally centred**, with a `Clear` first (:2264).

**Label** — `PILL_LABEL` (:2606): `↓ back to live · ctrl+End`. Jack's wording; the gates match only
the substring `back to live`, so a rewording that keeps it passes.

**Clearing** — `go_live()` (:869) sets `unseen = false` (and clears any selection). It is reached by
`scroll_to_live()` (:862) — which also sets the offset to `None` — and by `scroll_down` when it
arrives at the bottom (:832). So the pill and the offset are cleared together at every "go live"
entry point.

**Not on the full-screen view.** The `transcript_screen` branch (:2041) renders before the
prompt-screen pill draw (:2264): PgUp/PgDn keep scrolling there — the same offset drives both
screens — but the pill and selection are prompt-screen features.

## 4. Freeze during a selection

Mouse reporting is the selection mode: the terminal is switched to `1000h` + `1002h` + `1006h`
(cell + button-drag + SGR), explicitly **not** `1003h`, and restored on exit
(`crates/jack-cli/src/interactive.rs:252`, restored at :271). Gate17
(`tui_pty.rs::gate17_mouse_reporting_is_the_selection_mode_set`) asserts those three bytes and the
absence of `1003h`.

- **Start** (`selection_start`, :943): the cell is clamped into the pane; if the view is live it is
  **pinned at the tail first**, then the selection is published — so the very next frame already
  holds position.
- **Extend** (`selection_extend`, :960): updates the focus cell. Nothing else moves.
- **Freeze**: the auto-follow guard (:2171-2189) treats a pinned offset **at the tail** as "live
  again" **unless a selection is open** (`o >= tail && !selecting`). Combined with the absolute
  offset, output during a held drag cannot re-anchor the view.
- **Finish** (`selection_finish`, :977): the release cell is folded into the focus, the text is
  copied, and the view returns to live **only if it is still at the tail**; a drag that began above
  the fold stays pinned after release.

## 5. Copy on release

Copy fires on the release event when the selected text is non-empty (:993); the live-resume check
that follows starts at :1001.

**Text extraction** (`selection_text`, :2622): only recorded transcript-pane rows are considered, so
the composer and the status row can never leak into the payload. The two endpoints are ordered
(:2610); rows between them are walked in order. A row whose `continuation` flag is set joins the
previous row with **no** separator when the previous row's text reached the pane's right edge (the
wrap broke a word) and with **one space** when it did not (the wrap broke at whitespace, which the
display consumed). A non-continuation row starts a new logical line. Wide-glyph continuation
placeholders (`CELL_CONTINUATION`, :328) are dropped and each selected piece is right-trimmed of
padding (:2650, :2654).

**Payload** (`osc52`, :2665): `ESC ] 52 ; c ; <base64> BEL` — selector `c` (clipboard), base64 over
the UTF-8 bytes, from a local standard-alphabet encoder (`base64_encode`; unit-tested against RFC
4648's `Man` → `TWFu`). The gate compares the emitted bytes **exactly**, so "one line" is measured,
not inferred.

**Count**: the hint is `copied N chars` where `N = text.chars().count()` — Unicode scalar values of
the copied text, not bytes and not terminal cells. The gate asserts
`copied {token.chars().count()} chars` for a 179-character ASCII token, so the literal follows the
token rather than being typed.

**Hint lifetime**: the status row shows the hint for **2 seconds** after the copy
(`elapsed() < Duration::from_secs(2)`, :2397), below a real status/error and above the idle hints.

**Fallback**: OSC 52 is written only when stdout is a tty (:1023). Separately, the same text is
piped into the first of `wl-copy`, `xclip -selection clipboard`, `xsel --clipboard --input` found on
`PATH` (`clipboard_tool`, :2702), best-effort in a spawned thread (`copy_to_clipboard`, :1020).
**Two conditions must both hold before any tool runs** — a display (`DISPLAY` or `WAYLAND_DISPLAY`,
:1028) and a tool on `PATH` — and a bare pty session has neither. Its failures are unobservable by
construction: the child's stdout and stderr go to `Stdio::null()` and its exit status is dropped
(`let _ = child.wait()`). `clipboard_tool` has exactly **two** references in the tree at this rev —
the call site (:1031) and its definition (:2702) — and none in any test. This page therefore claims
nothing about the fallback except that the code exists as described.

## 6. Keys and how they relate

| Input | Effect | Where |
|---|---|---|
| `ctrl+End` | `ScrollCmd::End` → go live (offset `None`, pill cleared, selection cleared) | `interactive.rs:2436`; `tui.rs:862`, :869 |
| `End` with an empty composer | same as `ctrl+End`; with text in the composer, bare `End` stays "end of the line" | `interactive.rs:2439` |
| `PgUp` / `PgDn` | scroll 10 rows; reaching the bottom is go-live | `tui.rs:821`, :832 |
| `Home` with an empty composer | scroll to the top | `interactive.rs:2430-2432` |
| `Shift+Up` / `Shift+Down` | scroll one row, always | `interactive.rs:2393-2398` |
| `Up` / `Down` | scroll one row **only** with an empty composer; otherwise history | `interactive.rs:2405-2424` |
| `ctrl+O` | toggle the full-screen transcript view; orthogonal to scroll state (does not touch offset, pill or selection) | `tui.rs:1059` |
| click on the pill | same as `ctrl+End` | `tui.rs:802` |

`PgDn` to the bottom and `ctrl+End` reach the same end state; `ctrl+End` differs only in working
while the composer holds text.

## 7. Non-coverage (declared)

1. **No reference observation.** Nothing here is compared against the predecessor; the strings are
   Jack's and the issue explicitly leaves them to Jack's look (#319).
2. **The pill's full wording, glyph and centring are not pinned** — both pill gates match the
   substring `back to live`.
3. **Selection is mouse-primary only.** No gate drives keyboard selection, and no gate starts a
   selection below the fold.
4. **The system-clipboard fallback is implemented, best-effort and unwitnessed.** It needs both a
   display and a tool on `PATH`, neither of which a CI pty session has; its failures are
   unobservable by construction, and no test references it. Nothing on this page claims it works.
5. **Copy is asserted for one shape**: a 179-character single-line ASCII token that must wrap. A
   multi-byte selection, a selection spanning non-adjacent logical lines, and a drag whose release
   lands outside the pane are not exercised.
6. **CI does not read this page.** No job in the repo runs a check over `docs/spec/**` (the self-map
   gate's scope is `crates/**`), so a green pipeline on this file licenses "markdown added, no repo
   gate objected" and not one statement below. Every `file:line` here rests on a read at `a37e8c30`,
   not on a pipeline row.
