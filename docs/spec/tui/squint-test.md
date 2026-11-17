# Spec: the squint test — four images that answer "does it look like Jack?" (#319)

**Area:** `area::tui` · **Issue:** #319 (done-when item 1) · **Status:** Jack design, produced at the
end of the `tui-parity` CI job from that job's own captures. The AFTER panels carry **captured**
colour; the BEFORE panel is a **reconstruction** with none.
**Observed build:** — none. No reference binary was run for this page, and no live Jack binary either.
Every claim is an observation of `.gitlab-ci.yml`, of one committed masked fixture, of
`crates/jack-tui/src/theme.rs`, or of `conformance/tools/tui_screenshot.py` running its own
`--self-test` on this host.
**Anchor:** every `path:line` is declared at **`1c3e7937`** (`origin/main` when this page was written).
**Companion pages:** `speaker-identity.md` states the look itself and grades its **shape** (§7);
this page states the **instrument that renders it** and the arms that keep the instrument honest.
`parity-harness.md` describes the pty recorder whose captures every AFTER panel is built from.

> Clean-room reference material. No reference source was read and no reference binary was run.

---

## 1. What the squint test is

#319's last open clause is *"before/after screenshots, dark and light, attached to the issue"*. The
test is a human's glance: open the images, and say without reading the text whether the second look
is Jack's own. It is the **operator's** gate; nothing here claims it passed.

What this page supplies is the evidence to judge, produced in CI so it does not depend on somebody
screenshotting a local build. Four images, and one sheet that stacks them:

| image | source | what it shows |
|---|---|---|
| **before-dark** | `conformance/fixtures/tui/capture-160x40/000-main-gfbbb9593ac/submit.txt` | the retired look: `  you ▸ hello world` / ` jack ▸ PARITYOK`. A **reconstruction**, not a capture (see §2) |
| **after-dark** | CI's own `artifacts/tui-capture-160x40/capture/submit.raw.txt` + `submit.attrs.json` | the current layer: `operator@jack ❯ …`, `» read … ✔ ok 0.0s · 2 lines`, `[jack] 00:00:00Z`, `│ PARITYOK`, painted in the colour the capture recorded |
| **after-light** | CI's own `artifacts/tui-capture-160x40-light/capture/submit.raw.txt` + `submit.attrs.json` | the same binary under `--theme light`, same grid, same captured colour path |
| **after-dark-80** | CI's own `artifacts/tui-capture-80x40-u8-words/capture/submit.raw.txt` + `submit.attrs.json` | the **SMALL SIZE** frame the done-when asks for: the same current look at 80x40, captured by the same job from the same binary, same captured colour path |
| **squint-test** | the four above | one sheet stacking four captioned panels, so the test is one glance |

**Four images, and the arithmetic is not the obvious one.** A "dark and light for both
looks" reading wants a `before-light`, and it would be a false witness: `git log -S LIGHT_TABLE --
crates/jack-tui/src/theme.rs` lands on `2d8338c7` ("feat(#319): … light theme"), so the light palette
**was added by #319 itself**. A pre-change image in light would depict a look that never existed, so
the renderer refuses it and says why in its docstring; the honest artefact has no `before-light`,
and there is still none.

What the artefact **does** carry is a second AFTER frame, and it exists for a different clause of the
same done-when: *"a screenshot at small size"*. The wide panels are all 160x40, so nothing wide
answers that. The job already records an 80x40 grid — `artifacts/tui-capture-80x40-u8-words/capture/`,
the #584 narrow-budget chain it records, re-records and diffs further up the same job — so
`after-dark-80.png` is painted from that capture **and nothing new is captured for it**. It is an
AFTER, not a BEFORE: it photographs this job's own build, carries real sidecar colour, and its
caption says so. So the count is **four images = BEFORE (dark only) + three AFTERs (wide dark, wide
light, small-size dark)**, and the missing `before-light` is a refusal while the extra AFTER is the
done-when answered.

The BEFORE grid is committed and already graded for shape by `check_speaker_identity`
(`docs/spec/tui/speaker-identity.md` §7); the AFTER grids are the ones the same job graded moments
earlier. So the images are a **view** of evidence the job already trusts, not a new source of truth.

## 2. Colour in the AFTER panels is captured; the BEFORE panel has none

This is the one distinction that is easy to overclaim, so the page states it first.

**AFTER is captured.** `tui_parity_gate.py --record` writes, per script step, the text grid
(`<step>.raw.txt`, the pyte display verbatim) **and** a colour sidecar `<step>.attrs.json` —
`{row: {col: [fg, bg]}}`, each entry `"default"` or a 6-digit hex. That sidecar is read out of the
pyte screen **buffer**, which keeps its attributes even though `screen.display` drops SGR. The
renderer paints those pixels from that sidecar and from nothing else, so the colour in `after-dark`,
`after-light` and `after-dark-80` is a property the job **observed**, not one it invented. An
unrecognised token is a **hard error** naming the token (`resolve_colour`) — never a silent
substitution, which would be a plausible-looking wrong image.

**BEFORE is not.** `conformance/fixtures/tui/capture-160x40/000-main-gfbbb9593ac/` predates the
writer that emits raw and attribute sidecars (`conformance/fixtures/tui/capture-160x40/README.md`), so
its `submit.txt` is a **normalised** grid: no `.raw.txt` sibling, no colour sidecar, and nothing to
recover. It is therefore rendered with `--attrs` **absent**, on the dark canvas only, and its caption
says so **inside the image**: that the frame is reconstructed from a masked fixture, that
`<BANNER>`/`<HINTS>` are drawn as the literal text that fixture carries, and that there is no light
counterpart because the palette did not exist. Nothing is elided and no colour is fabricated for it.
The YAML then **proves** no colour was fabricated: every colour in the before image must lie on the
canvas-to-ink blend line (§4).

## 3. The values the renderer owns, and the ones it does not

A terminal frame has no page colour of its own — the terminal supplies it — so the renderer must
choose a canvas. Choosing is a picture-framing decision, not a product claim, and the tools' own
constants say so:

| constant | dark | light | status |
|---|---|---|---|
| `CANVAS` (the page) | `#0B100D` | `#F4F7F5` | **renderer-owned**; the dark value happens to equal `CardBg` in `theme.rs`, the light one is a neutral paper white and is deliberately **not** a token |
| `DEFAULT_FG` (a cell the sidecar calls `"default"`) | `#D7E3DB` | `#1B2A22` | **renderer-owned**; the terminal's own ink is not in any sidecar |
| `CAPTION_FG` (the label strip) | `#8FA899` | `#445C50` | **renderer-owned**; the caption is not product UI at all |

Everything else in an AFTER image is the capture's: those hexes are copied verbatim from
`submit.attrs.json`. No renderer constant is read by any test as evidence about the product.

## 4. What is graded, and where

**The renderer uses Pillow and DejaVu Sans Mono.** `tui_screenshot.py` needs a real font — the glyphs
are drawn by a font engine, not a hand-authored bitmap — so the `tui-parity` job installs
`fonts-dejavu-core` (`:2427`) and `pillow` into its venv (`:2429`). Both are installed **in that job**
rather than a second one, so the images come from the same binary the job just built and captured; a
renderer in its own job would have to re-record the frames and could photograph a different build.

**Glyph coverage is asserted, not hoped for.** A missing glyph draws as `.notdef` — a hollow box —
which yields a plausible-looking wrong image. Before painting, every distinct character in the grid is
rendered once and compared against a deliberately absent codepoint's bitmap; a match is a hard error
naming the codepoint (`assert_glyph_coverage`). The characters these grids carry are `· » ─ │ ▸ ✔ ❯`,
all covered by DejaVu Sans Mono.

**Where it runs.** At the **end of the existing `tui-parity` job** (`.gitlab-ci.yml`), after the
capture and the colour verdicts: `--self-test` first, then `before-dark.png`, `after-dark.png`,
`after-light.png`, `after-dark-80.png`, then `--sheet artifacts/squint/squint-test.png` stacking the
four. The job's `artifacts: paths:` block uploads `artifacts/squint/` (`:3749`), so the images are a
CI artifact. No PNG is committed to this repo.

**Five discrimination arms, so the renderer cannot be green asserting nothing.** `--self-test`
runs before any image is written and grades:

1. **seven bad colour tokens are refused**, each naming its token (`#ff0000`, `ff000`, `red`,
   `ff0000ff`, `""`, `defaults`, `0x303030`), while `"default"` and a 6-hex token resolve;
2. **a blank grid is measurably FLAT** (one colour, zero painted pixels) and a painted grid is not —
   which is what makes a one-colour file impossible to ship as "the after image";
3. **placeholder tokens survive as literal text** (`<BANNER>`, `<HINTS>`) and paint pixels — the
   before fixture is full of them, so a masking bug would quietly delete the rows the before image
   exists to show;
4. **the attributes reach the pixels**: a `ff0000` cell in the sidecar is present in the rendered
   image, which is the property the AFTER panels depend on;
5. **the tofu detector fires** on an absent codepoint and passes on the measured glyph set.

**The YAML then adds a second, independent read** from outside the script — the failure mode being a
renderer that exits 0 having written a blank file. Each image is opened and checked on four axes: it
exists and is non-empty; its pixel size is exactly pad + cols × cell and pad + caption + rows × cell,
recomputed from its own `<out>.json` manifest (so a font swap cannot smuggle in a wrong geometry); it
is **not flat** (more than one colour, at least 2000 painted pixels); and its **colour provenance**
holds — for the three AFTER images, a colour that exists **only** in the capture's sidecar must
appear in the pixels, which is what proves the palette actually reached them; for the BEFORE image
the test is the reverse, that **every** colour lies on the canvas-to-default-ink line, which is what
proves no colour was fabricated for a frame that never had any. The small-size frame is checked the
same way as the wide ones but with `80,40` as its expected grid, so a stale or blank panel cannot
stand in for it. The sheet is checked as a sheet: four panels in the order before-dark /
after-dark / after-light / after-dark-80, panel sizes equal to the frames on disk, and the geometry
recomputed from pad, title block and gutters.

**The `#` rule the job obeys.** Any step that inlines Python uses the `- |` literal block: in a
folded `>-` scalar a `#` begins a comment that swallows the following statements, producing a green
job that asserts nothing — the defect `lint-gates` records at the `kanban-node-gate` banner. The
plain-scalar render lines carry no ` #` and no `: ` for the same class of reason.

## 5. Non-coverage

1. **One image is not a capture, and is labelled as a reconstruction.** Colour in the AFTER panels is
   captured; the BEFORE panel has no colour and no raw grid to have colour in, so it witnesses the
   retired look's **shape** only. It is dark-only because the light palette did not exist before #319.
   The small-size frame is an AFTER and is captured, but it is only a **dark** capture: no 80x40
   light chain exists, so "small size" is answered in dark and is not claimed in light.
2. **The squint test is the operator's judgement.** #319 calls a glance at a live bundle "the real
   gate"; this page produces the images to glance at and does not claim the gate passed.
3. **The renderer's canvas, default ink and caption colour are not product claims.** Three constants,
   listed in §3, are the renderer's own framing decisions; no test reads them as evidence.
4. **No compile or test run on this host (#412).** The Python and the YAML are the specification; CI
   is where the images and the job's trace come from. What was measured here is the self-test and the
   repo gates, not the rendering.
5. **The images are images, not a capture chain.** No `capture-160x40-*` chain and no new 80x40 chain
   was recorded for #319 — the AFTER panels reuse the grids the same job captures anyway (including
   the `tui-capture-80x40-u8-words` chain it records for #584), and the BEFORE grid already exists.
