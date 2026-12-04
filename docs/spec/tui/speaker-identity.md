# Spec: Jack's own look — the user and Jack turns are different speakers (#319)

**Area:** `area::tui` · **Issue:** #319 · **Status:** Jack design, witnessed by renderer units at the
seam and four executed pty gates; **not** yet by a colour-carrying capture
**Observed build:** — none. The predecessor CLI was not launched for this row, and no reference source
was read. Every claim below is an observation of Jack's own renderer, its tests, or a recorded grid.
**Anchor:** every `path:line` is declared at **`f6d9a7c7`** (`origin/main` when this page was written).
**Companion pages:** `header-rule.md` (the session header row, which is *not* Jack's turn header),
`footer-chrome.md` (the bottom chrome), `transcript-repaint.md` (how the transcript pane is painted),
`tool-output-fold.md` (the tool layer this page only distinguishes, never restates).

> Clean-room reference material. No reference source was read and no reference binary was run.

---

## 1. The problem this page answers

> "it is really hard to say which message is jack which is user… they look a lot like
> the other CLI… I was hoping we have our own hacky style." — operator, 2026-10-26 (#319)

Two defects, and they are **different defects**: (1) the two speakers are not distinguishable at a
glance; (2) the whole surface reads as another product's. #295 polished details *inside* that look;
this page is the look itself.

The rule the page states: **every speaker is identified by a SHAPE, not only by a hue.** The hue is
the second signal. That ordering is what makes the `NO_COLOR` path (§5) a variant rather than a
degradation, and it is why a monochrome grid can still witness the separation (§7).

## 2. The user's turn is a command on a band

The user's turn is drawn as if typed at a shell: a prompt wordmark, then the text.

`USER_PROMPT` is `operator@jack ❯ ` (`crates/jack-tui/src/tui.rs:57`) and a continuation row is 16
spaces of `USER_CONT` (`:61`), so a multi-line turn keeps one left edge rather than starting each row
with a fake prompt. A thin rule above the turn opens a new exchange: `EXCHANGE_RULE` is `─` (`:82`),
expanded to the pane width at draw time by `decorate_row` (`:5721-5728`) — the transcript stores one
glyph rather than a width-dependent run, so the frame is not baked into the model.

The band is a **background**, never a foreground: the row's own spans keep their colour and the band
is applied as `.bg(band)` behind them, then padded to the full width so the tint ends at the pane edge
rather than at the last character (`:5743-5753`). `Token::UserBand` is documented as a background-only
token for exactly this reason (`crates/jack-tui/src/theme.rs:90`), and the fill reads it at
`crates/jack-tui/src/tui.rs:5738`. A conversation with no user turn therefore draws no tint at all —
the band is not a full-screen wash.

## 3. Jack's turn is a machine answering, behind a full-height gutter

Jack's reply is an output **block**, not a labelled paragraph. The block is hung on a gutter bar that
runs the full height of the reply: `JACK_GUTTER` is `│ ` (`crates/jack-tui/src/tui.rs:78`), drawn in
the receded accent `Token::SpeakerJackDim` (`theme.rs:87`) while the label uses the full accent
(`theme.rs:85`).

The header is `[jack]` — `JACK_LABEL` (`tui.rs:65`) — plus a dim clock, replacing the arrow-style
prose label. The clock is a **pure function of a pinnable value**: `header_clock` (`:5864`) reads
`JACK_TUI_CLOCK` (`CLOCK_ENV`, `:68`) when the capture harness sets it, so a recorded grid is
byte-identical across runs. A live wall clock leaking into a capture would make every parity
comparison spurious.

Two consequences worth stating, because both are rules rather than incidental:

- **A blank separator row keeps the bar.** The gutter is not closed over a paragraph break; every row
  of the reply is prefixed, so a drag-select of the block carries a straight left edge (`:2721-2733`).
- **This mark is copied by a drag-select, deliberately.** #173's space-only gutter rule was
  superseded *for this one mark and no other*: the operator's newest look wins here, and the reasoning
  block (`THINKING_PREFIX`, `:87`) still carries no frame glyph so a select copies only the text
  (`:84-86`).

A child agent's answer hangs on Jack's same gutter and label, so a sub-agent's output reads as any
other answer rather than as a third speaker (`:386`).

## 4. One accent, and the rest is semantic

The palette is 19 **semantic** tokens, not hues (`crates/jack-tui/src/theme.rs:133`, `Token::ALL`).
A new *meaning* is a new variant; a new *shade* of an existing meaning is a value change in a table,
never a new token. This page adds no token.

| token | dark | light | meaning |
|---|---|---|---|
| `SpeakerJack` | `#39ff88` phosphor | `#0f7a3f` | Jack's one signature accent: `[jack]`, the spinner, accent marks |
| `SpeakerJackDim` | `#1f8a4c` | `#5b9a74` | the same accent receded — the gutter bar |
| `SpeakerUser` | `#7fd7ff` cool cyan | `#005f87` | the operator's voice: prompt glyph and body |
| `UserBand` | `#12241a` | `#eef7f1` | the faint band behind a user turn — background only |
| `Rule` | `#3a3a3a` | `#c8c8c8` | the exchange divider |
| `Success` | `#4fd37a` | `#0f7a3f` | `ok`, a done badge |
| `Warning` | `#ffb000` | `#9a6100` | `warn`, a slow badge |
| `CardBg` | `#0b100d` | `#e9efeb` | a live tool card, one notch off chat |

The user's hue is deliberately **not** a shade of Jack's: a common accent for both would recreate
defect (1). `CardBg` is darker than chat in dark and lighter than chat in light, in both cases so tool
output reads as its own layer — the *relationship* is the contract, not the value.

## 5. Toxic, light, dark, and no colour

`Theme::toxic()` is the default (#795) — the operator's one opinionated default, with no setting and
no asking. It is the classic-client look: nick-prefixed composer and turns, the `-!-` notice voice,
the member bar. `Theme::dark()` and `Theme::light()` are the drawn-gutter vocabulary, the dark one
being what this spec's token table describes, and `light` re-picks every value so the accent, the band
and each status word stay legible on white.

`irc` is kept as an **alias** for `toxic` on every path that names a theme (`--theme irc`,
`ui.theme: "irc"`, `JACK_THEME=irc`), so a config or habit from before the rename keeps the same
palette. Both spellings resolve to the same theme; only the name differs.

Selection is a pure function, `from_vars` (`:262`), reachable from the process through `from_env`
(`:249`), in this order:

1. `NO_COLOR` set and **non-empty** ⇒ `mono()`;
2. `JACK_THEME=toxic|irc|light|dark` (case-insensitive) ⇒ that theme;
3. a `COLORFGBG` whose **last** field parses as `>= 7` ⇒ light (`background_is_light`, `:283`);
4. otherwise **toxic**.

A light terminal is offered to `light` rather than a light variant of `toxic`: the toxic table is
picked against a dark background (a deep-blue bar, pale brackets, near-black card fills), so the one
decision step that already works is kept. An operator who wants the classic look on a white terminal
says `JACK_THEME=toxic` and gets it — an explicit name outranks the detection.

An empty `NO_COLOR` does not disable colour — a set-but-empty variable is a shell artefact, not an
instruction. In `mono()` every token is `Rgb::DEFAULT_FG`, i.e. `Color::Reset` (`resolve`, `:209`), so
the renderer draws in the terminal's own foreground. `is_mono()` (`:243`) is what lets the renderer
substitute a shape for a hue; the band is dropped rather than reverse-videoed, because a wash would
fight the terminal's own palette while the glyphs already separate the speakers (`tui.rs:5736-5739`).

## 6. The mark on startup

`banner_lines` (`crates/jack-tui/src/tui.rs:5767`) draws Jack's own wordmark, in three tiers:

| frame | mark |
|---|---|
| `< 40` cols or `< 24` rows | nothing — the mark must never squeeze the transcript |
| `40..=60` cols | one row, `░ JACK ░` (`:5776`) |
| `> 60` cols | the six-row ANSI-Shadow block wordmark (`:5779-5792`) |

The mark is drawn **only while the transcript is empty**, so it greets the operator at launch and
yields the screen at the first turn. It is the whole six-row mark and not its top three: the top three
rows are exactly the part of each letter still open at the bottom, so a three-row cut read as a
half-drawn stroke — #493 corrected that, and the fix keeps the intended typeface rather than inventing
a narrower one.

## 7. What is graded, and where

**At the renderer seam** — `crates/jack-tui/src/tui.rs::tests`:

| test | what it pins |
|---|---|
| `a_user_turn_is_a_command_on_a_full_width_band` (`:10033`) | the prompt wordmark on a band that reaches the pane edge |
| `jacks_reply_opens_with_its_header_and_hangs_on_the_gutter` (`:10079`) | `[jack]` header and the gutter on every body row |
| `no_color_keeps_the_shapes_and_drops_the_band` (`:10146`) | `mono()` keeps the glyphs, draws **no** band, and keeps the two speakers' marks **disjoint** |
| `user_turn_is_attributed_before_the_reply` (`:9998`) | the user's turn precedes and is distinguishable from the reply |
| `a_multiline_user_turn_renders_both_lines` (`:12088`) | `USER_CONT` keeps a wrapped turn on one left edge |

The colourless row is the one that cannot be graded anywhere else. The parity gate
force-neutralises `NO_COLOR` on every capture (`tui_parity_gate.py:5746`) and refuses to grade a
frame that carries no colour at all (`:2615`), so a `mono()` frame is reachable only from the
renderer seam. That test therefore pins presence *and* separation: no row may wear both marks, and
the reply keeps its `[jack]` header. Presence alone would pass a render that stamped both speakers'
shapes on one row — the exact ambiguity this page exists to remove.

**At theme resolution** — `crates/jack-tui/src/theme.rs::tests`: `no_color_wins_over_every_other_selector`,
`an_empty_no_color_does_not_disable_colour`, `a_light_terminal_background_selects_the_light_theme`,
`the_light_theme_rehues_the_accent_but_keeps_the_vocabulary`, and the #795 default pair
`no_env_at_all_leads_to_toxic` + `irc_is_an_alias_for_toxic`.

**Through the shipped binary** — `crates/jack-cli/tests/tui_pty.rs`, which asserts the attribution
shapes as **literals** (`:78`) because a wrong glyph is the defect's whole point:

| gate | what it witnesses |
|---|---|
| `gate8_user_turn_is_attributed_before_the_reply` | the submitted turn carries the speaker prefix (`:834` records the reason: a bare echo is the pre-#319 defect) |
| `gate29_a_bash_gutter_column_is_not_stripped` | Jack's gutter survives a tool result rather than being read-gutter-stripped |
| `gate30_a_read_result_gutter_is_stripped` | the *read* result is stripped — the two gutters are distinguished, not merged |
| `gate28_a_long_tool_result_never_swamps_the_chat_pane` | reshaped by #319: the folded badge names the whole line count |

The spinner lives in the same voice: `SPINNER_FRAMES` is the ASCII `.oOo.` wave (#766)
(`crates/jack-tui/src/status.rs:288`), indexed by `elapsed_ms / 120`, with `SPINNER_VERBS` beside it
(`:275`). A capture harness pins the elapsed origin through `JACK_TUI_ELAPSED_MS`
(`crates/jack-tui/src/tui.rs:72-73`) so the frame is reproducible.

**In the parity gate** — `conformance/tools/tui_parity_gate.py::check_speaker_identity`, which reads
a committed 160x40 grid rather than the renderer. It is the only grader of this row that runs against
a **capture**, so it is the one that would catch a renderer and a unit test agreeing with each other
while the painted screen drifted. It carries **no anchor line number on purpose**: the function is
newer than this page's `f6d9a7c7` anchor, where that line is unrelated text, so a `path:line` here
would resolve to the wrong content — the exact drift §7 exists to prevent. The symbol is the stable
citation; the line number is not.

| the rule asserts | the defect it names |
|---|---|
| the typist's turn matches `^operator@jack ❯ \S` | a bare echo — the pre-#319 reading where the two turns looked alike |
| exactly ONE such row | a prompt echoed or repeated, so the grid is not one exchange |
| a `[jack] <clock>` header row exists | the reply carries no speaker header at all |
| header row **below** the turn row | a header floating above the turn it is supposed to answer |
| some row opens with `│ ` | the reply has no straight left edge |
| no row wears **both** the wordmark and the gutter | the two speakers sharing a mark — the defect, whatever the colours |
| the served reply text sits on a gutter-prefixed row | Jack's answer flush-left, reading as unattributed text |
| no `jack ▸ …` / `Jack:` row | a rollback to the retired arrow label, reported as *that* rather than as a missing detail |

The accept arm is **measured, not invented**: it runs against
`conformance/fixtures/tui/capture-160x40-u1/007-main-ga31ae1e4/submit.raw.txt`, main's own U1 render,
so a rule that drifted from the renderer reds locally instead of only in CI. Six negative arms and a
reason-separation arm (absent header vs retired header must not read alike) sit beside it.

The rule is **Jack-side only**. The other CLI draws its typist as `you ▸ <text>`, so running this on
that side's grid would report the pre-#319 defect for a *correct* render there; the same stance
U4's footer rule takes. Its constants are read from the renderer (`USER_PROMPT` at
`crates/jack-tui/src/tui.rs:57`, `JACK_LABEL` at `:65`, the gutter at `:78`) rather than copied, so a
changed glyph reds the rule rather than silently de-syncing it.

## 8. Non-coverage

1. **Colour is witnessed in CI, but not as an image.** Every committed grid is monochrome, so the
   palette is graded from the `<step>.attrs.json` sidecar the capture writes, not from the grid.
   Slice 3 grades the DARK table on the settled `submit` frame. Slice 4 adds a `--theme light`
   capture of the same script in the `tui-parity` job and grades the LIGHT table with the same rule
   (`check_speaker_colour` takes the theme; the dark table is run on the same frame as a negative
   control, which must fail). That leg is **unverified here**: it runs on CI's binary, and nothing on
   this machine may drive the harness, so the passing light verdict is asserted by the job, not by
   this page. The `Done when` clause "a screenshot at small size still shows which blocks are the
   user's", dark and light, is **still not satisfied** by any page or gate: a colour-coded attribute
   map is not a screenshot, and the small-size leg needs an image the tree does not produce.
2. **The squint test is the operator's, not a lane's.** #319 says the live check on a CI bundle is
   "the real gate". Nothing here claims it passed.
3. **No local compile or test run (#412).** "Nothing compiles on this laptop". The named tests and
   gates are the specification; their CI status is the evidence, and this page asserts none of it was
   executed here.
4. **No reference comparison.** "No visual element is copied from the other CLI" is argued from Jack's
   own tree only: the constants in §2–§6 are Jack's, and the marks #319 named for replacement (`➜`-style
   arrow labels, borrowed box titles) do not appear in `tui.rs` at this anchor. Verifying the
   *negative* against a running predecessor would cross the clean-room boundary and was not done.
5. **Values a theme table owns are not contracts.** §4 records values so a reader can see the ordering
   (accent, receded accent, a different user hue); re-hueing the product is an edit to those tables and
   leaves this page's claims standing.
6. **The sub-agent badge's live tick is not graded here.** `⇢ agent:Explore "…"` (`tui.rs:3942`) and
   its `[running Nm]`/`[done]`/`[failed]` states are witnessed in `tui.rs::tests` (`:8554-8934`) but a
   settled capture cannot carry the in-flight tick; that belongs to the tool-layer page, not this one.
