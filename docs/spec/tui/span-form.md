# Spec: one duration, one shape, on every surface that prints a span (#295/U3)

**Area:** `area::tui` · **Issue:** #295 (row U3, span form) · **Status:** Jack design, graded at the
renderer seam by three units
**Observed build:** — none. The reference CLI was not launched for this row; every claim is an
observation of Jack's own formatter, its call sites, or a recorded grid.
**Anchor:** every `path:line` is declared at **`cab62972`** (`origin/main` when this page was written).
**Companion pages:** `live-status.md` (the live row's own `fmt_elapsed` path),
`reasoning-collapse.md` §2.1 (the reasoning pill's span), `tool-output-fold.md` (the tool card's
layout). Each states one surface's use; **this page states the rule that binds them**, which is why it
exists as a page rather than as a cross-reference between the other two.

> Clean-room reference material. No reference source was read and no reference binary was run.

---

## 1. The defect this row removes

Three surfaces print the same elapsed time, and they disagreed about it. At `4eefc933`, before this
row, each had its own format string:

| surface | before (`4eefc933`) | a 5-minute call drew |
|---|---|---|
| `status::fmt_elapsed` (the live row) | minute form | `5m00s` |
| `tool_render::card_header` / `run_summary` | `{secs:.1}s` | `300.4s` |
| `tui::thinking_lines` (the reasoning pill) | `{secs:.0}s` | `300s` |

So a single frame could carry **one span in three shapes**: `5m00s` in the live row, `300.4s` on the
collapsed card beside it, `300s` on the reasoning pill. The operator had to work out that three
numbers were the same duration.

## 2. The rule: one formatter, each surface keeps its own decimals

`status::fmt_span` (`crates/jack-tui/src/status.rs:673`) is the single formatter all three call:

```rust
pub fn fmt_span(secs: f64, decimals: usize) -> String {
    let total = secs.max(0.0);
    if total >= 60.0 {
        let whole = total.floor() as u64;
        format!("{}m{:02}s", whole / 60, whole % 60)
    } else {
        format!("{:.*}s", decimals, total)
    }
}
```

Two properties, and the second is what makes the change safe:

1. **A span of a minute or more draws in the minute form** — `2m03s`, `5m00s` — on every surface.
2. **A shorter span keeps the caller's own decimal count.** The `decimals` argument is the surface's,
   so `0.2s`/`12.4s` on a tool card and `42s` on a reasoning pill are unchanged.

That second property is the whole reason the change could land: **every sub-minute frame is
byte-identical to before**, so the many pinned grids and units that already assert `0.0s` and `42s`
neither needed rewriting nor were silently invalidated. Only long spans changed.

The `max(0.0)` clamp is deliberate: a clock that went backwards yields `0.0s`, not `-0.0s`.

## 3. The three call sites

| caller | `decimals` | a long span reads | anchor |
|---|---|---|---|
| `tool_render::card_header` | `1` | `2m03s` | `crates/jack-tui/src/tool_render.rs:885` |
| `tool_render::run_summary` | `1` | `5m00s` (sum of members) | `crates/jack-tui/src/tool_render.rs:1039` |
| `tui::thinking_lines` | `0` | `5m00s` (the pill) | `crates/jack-tui/src/tui.rs:6257` |

`run_summary` sums its members' durations **before** formatting (`:1039`), so three 100 s calls read
`5m00s` rather than three separate `100.0s` entries.

The live row does **not** call `fmt_span`: its own path is `fmt_elapsed` (`status.rs:655`, used at
`live-status.md` §:36). The two share the minute form, and that agreement is a pinned assertion rather
than a convention (§4) — the row already had this shape, and the point of the row is that they must
not drift apart.

## 4. What is graded, and where

All three graders are at the renderer seam; no pty grid can carry this (see §5).

**The formatter's own table** —
`crates/jack-tui/src/status.rs:1096::span_formatting_agrees_across_the_surfaces` asserts, as literals:

- sub-minute decimals survive: `(0.2, 1) → "0.2s"`, `(1.5, 1) → "1.5s"`, `(42.0, 0) → "42s"`,
  `(59.9, 1) → "59.9s"`;
- the minute switch at 60 s: `(60.0, 1) → "1m00s"`, `(123.4, 1) → "2m03s"`, `(123.0, 0) → "2m03s"`,
  `(300.4, 1) → "5m00s"`, `(300.0, 0) → "5m00s"`;
- **agreement with the row's own path**: `fmt_span(123.0, 1) == fmt_elapsed(123_000)` (`:1109`);
- **a backwards clock**: `(-5.0, 1) → "0.0s"` (`:1111`).

The `fmt_span == fmt_elapsed` line is the one that keeps the two from drifting: it would be easy to
"improve" either side and leave the frame disagreeing again.

**The two surface units**, each asserting the rendered row rather than the formatter:

- `crates/jack-tui/src/tool_render.rs:1754::a_long_call_names_its_span_in_the_minute_form` — a card
  reads `$ cargo test  ✔ ok 2m03s · 3 lines`, and a three-member run reads `▸ 3 reads  ✔ ok 5m00s`.
- `crates/jack-tui/src/tui.rs:7443::a_long_thought_names_its_span_in_the_minute_form` — the pill reads
  `  ⋯ thought 5m00s`.

**Kept honest by units this row did not touch** — the pinned card and pill shapes that assert the
sub-minute form still hold: `a_card_header_carries_its_result_before_the_pinned_line_count`,
`run_summary_aggregates_by_verb_in_first_seen_order`, and
`thinking_fold_is_one_line_when_collapsed`. Their continuing green is the evidence that the
byte-identical claim in §2 is real rather than asserted.

## 5. Non-coverage

1. **No grid on record draws a minute-form span.** The claim is about *long* spans, and
   `grep -rl "m[0-9][0-9]s" conformance/fixtures/tui/capture-160x40*/` returns nothing: the committed
   U6 tool-card chain's only drawn spans are `0.0s`, because the mock call returns immediately. A
   capture of `2m03s` would need a gateway that genuinely held the connection for minutes plus a
   scripted `wait` long past `DEFAULT_READY` (25 s). **The minute branch has never been exercised on a
   terminal — only at the renderer seam.**
2. **The reference's own shape is relayed, not captured.** The compound `(2m 3s · ↓ 12.1k tokens)`
   comes from #295 note 14874; no capture of the running reference was taken for this row. The
   *decision* to adopt that form rests on the note, not on a recording.
3. **The sub-minute half is graded by argument, not by comparison.** Every sub-minute frame is
   byte-identical by construction (each surface keeps its own decimal count), and those shapes are
   pinned by the untouched units — but "byte-identical to before" is an argument from the diff, not a
   capture-vs-capture comparison.
4. **No compile or test run was performed on this host (#412).** The named units are the
   specification; their CI status is the evidence.
