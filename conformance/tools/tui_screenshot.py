#!/usr/bin/env python3
"""tui_screenshot — render a pyte text grid (plus its colour sidecar) into a PNG (#319).

WHAT THIS IS
------------
`tui_parity_gate.py --record` writes, per script step, a TEXT grid (`<step>.raw.txt`, the pyte
display verbatim) and a SPARSE colour sidecar (`<step>.attrs.json`, `{row: {col: [fg, bg]}}`,
`"default"` or a 6-digit hex, lowercase, no `#`). This tool turns that pair into one PNG so the
#319 squint test — "look at it before, look at it after, on dark and on light" — becomes an
artifact of the job that CAPTURED the frame, rather than a claim in a comment.

It renders; it does not capture. There is no PTY here, no binary, no network. The pixels are a
function of (grid text, sidecar, theme, font) and nothing else, so the same inputs produce the
same bytes on any host that has Pillow and DejaVu Sans Mono.

THE CANVAS IS A SCREENSHOT CANVAS, NOT A PRODUCT TOKEN
------------------------------------------------------
A terminal frame has no background of its own: the terminal supplies it, and every cell the
sidecar does NOT name is "whatever the terminal does". So the renderer has to CHOOSE a page
colour, and choosing is a picture-framing decision, not a product claim. The two values are:

    dark   #0B100D   (equal to `Theme::dark()`'s CardBg, the darkest layer in the dark table)
    light  #F4F7F5   (a neutral paper white; NOT a `theme.rs` token, deliberately)

and the same is true of `DEFAULT_FG`, the colour used for a cell whose sidecar says the terminal
default. Neither value is read by any test as evidence about the product. The PRODUCT colours in
an image are exactly the ones the sidecar carries; those are copied verbatim from the capture and
never substituted (an unrecognised token is a hard error, see `resolve_colour`).

HONESTY: WHAT THE BEFORE IMAGE IS, AND IS NOT
---------------------------------------------
The #319 before frame is `conformance/fixtures/tui/capture-160x40/000-main-gfbbb9593ac/submit.txt`
— the retired pre-#319 look. It is a **normalised** pyte grid recorded before the recorder wrote
raw sidecars or attribute sidecars (`fixtures/tui/capture-160x40/README.md`), so:

  * it has NO `.raw.txt` sibling, so it is not even the verbatim display (blank rows dropped);
  * it has NO colour at all, and there is nothing to recover — `screen.display` never carried SGR;
  * the LIGHT palette did not exist before #319, so a before/light image cannot exist.

Hence the before image is passed with `--attrs` ABSENT, rendered on the dark canvas only, and its
caption says in the image itself that it is a reconstruction from a masked fixture, not a
screenshot. No colour is invented for it. The honest claim of this tool's output is therefore
BEFORE = dark only, AFTER = dark + light, and the AFTER half is a real capture of the CI-built
binary (`submit.raw.txt` + `submit.attrs.json`).

Masked placeholder tokens in the normalised fixture (`<BANNER>`, `<HINTS>`, elsewhere `<REPLY>`,
`<THOUGHT>`, `<SPINNER>`) are drawn as the LITERAL text they are. Nothing is elided: what the
fixture says is what the image shows.

GLYPH COVERAGE IS ASSERTED, NOT HOPED FOR
-----------------------------------------
A missing glyph renders as `.notdef` — a hollow box — which produces a plausible-looking, wrong
image. So before painting, every distinct character in the grid is rendered once and compared
against a deliberately absent codepoint's bitmap; a match is a hard error naming the codepoint
(`assert_glyph_coverage`). The characters these grids actually carry are `· » ─ │ ▸ ✔ ❯`, and
DejaVu Sans Mono covers all of them.

Usage
-----
    tui_screenshot.py --grid <grid.txt> [--attrs <grid.attrs.json>] --out <file.png>
                      [--cols 160] [--rows 40] [--theme dark|light]
                      [--caption TEXT] [--font-size 16] [--pad 10]
    tui_screenshot.py --out <sheet.png> --panels a.png b.png c.png [--sheet-caption TEXT]
    tui_screenshot.py --self-test

`--caption` draws a label strip above the frame (it wraps; `\\n` forces a line break) and is how
provenance travels INTO the image: which pipeline, which binary, and — for the before frame — the
reconstruction warning. A `<out>.json` manifest is written beside every image declaring the
geometry that was actually produced, so a caller can assert against it instead of trusting the
renderer's exit status.

`--self-test` is pure Python: no PTY, no capture, no network. It asserts that an unknown colour
token is refused, that a blank grid is measurably FLAT (one colour, zero painted pixels) while a
painted grid is not, that `<BANNER>` survives as literal text, that the attrs path reaches the
pixels, and that the tofu detector both fires on an absent codepoint and passes on the measured
glyph set.

Exit: 0 wrote the image(s); 2 refused (unreadable grid, unknown colour token, missing font,
missing glyph, bad geometry). A refusal never leaves a zero-byte or blank PNG behind.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys

try:
    from PIL import Image, ImageDraw, ImageFont
except ImportError:  # pragma: no cover - exercised only on a host without Pillow
    sys.stderr.write(
        "REFUSED: this renderer needs Pillow (pip install pillow) and DejaVu Sans Mono "
        "(apt-get install fonts-dejavu-core); a PNG cannot be written without them\n"
    )
    sys.exit(2)


class ScreenshotError(RuntimeError):
    """A refusal: the inputs cannot honestly become the image the caller asked for."""


# --- the screenshot canvas (see the module docstring: NOT product tokens) ---------------------
THEMES = ("dark", "light")
CANVAS = {"dark": (0x0B, 0x10, 0x0D), "light": (0xF4, 0xF7, 0xF5)}
DEFAULT_FG = {"dark": (0xD7, 0xE3, 0xDB), "light": (0x1B, 0x2A, 0x22)}
CAPTION_FG = {"dark": (0x8F, 0xA8, 0x99), "light": (0x44, 0x5C, 0x50)}

FONT_CANDIDATES = (
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
)

CAPTION_FONT_SIZE = 14
CAPTION_LEADING = 5
CAPTION_GAP = 10
SHEET_GUTTER = 10

# Codepoints DejaVu Sans Mono does not have, used to capture the `.notdef` (tofu) bitmap. They
# are in Unicode's plane-16 space precisely so that no real font ships them. Two probes, not one:
# if this font DID draw a real glyph for either, their bitmaps would disagree and
# `notdef_signature` refuses rather than guessing. Measured on DejaVu Sans Mono 2.37 (Pillow 11.3),
# U+10FFFD and U+F0000 both render the same hollow-box bitmap, while U+E0FFF renders NOTHING —
# which is why a probe that draws no ink at all is rejected below instead of being trusted: it
# could not tell a tofu glyph from a blank cell.
NOTDEF_PROBES = ("\U0010FFFD", "\U000F0000")

# The characters measured in these 160x40 grids. Used only by the self-test's positive control on
# the tofu detector; the render path asserts whatever the grid actually contains.
MEASURED_GLYPHS = "\u00b7 \u00bb \u2500 \u2502 \u25b8 \u2714 \u276f"

_HEX6 = re.compile(r"^[0-9a-fA-F]{6}$")


# --- colour resolution -----------------------------------------------------------------------
def resolve_colour(token, theme, channel, where):
    """Resolve one sidecar colour token. `channel` is `"fg"` or `"bg"`.

    The ONLY accepted forms are `"default"` and a 6-digit hex string, which is exactly what
    `tui_parity_gate.py`'s `attrs()` closure can write from a pyte cell. Anything else raises and
    names the token: a renderer that approximated an unrecognised colour would produce an image
    that looks fine and is not the capture, which is the one failure this tool must not have.
    """
    if theme not in THEMES:
        raise ScreenshotError("unknown theme %r at %s: expected one of %r" % (theme, where, THEMES))
    if not isinstance(token, str):
        raise ScreenshotError(
            "colour token %r at %s is not a string: expected 'default' or 6 hex digits"
            % (token, where)
        )
    if token == "default":
        return CANVAS[theme] if channel == "bg" else DEFAULT_FG[theme]
    if not _HEX6.match(token):
        raise ScreenshotError(
            "unresolvable colour token %r at %s: expected 'default' or 6 hex digits such as "
            "'ff0000', and refusing to guess what this one meant" % (token, where)
        )
    return (int(token[0:2], 16), int(token[2:4], 16), int(token[4:6], 16))


# --- inputs ----------------------------------------------------------------------------------
def load_grid(path, cols, rows):
    """Read a grid file into `rows` lists of exactly `cols` single characters.

    Rows are truncated to `cols` and padded with spaces; missing rows are added as blank rows.
    A NORMALISED grid (the before fixture) legitimately has short, ragged rows and no trailing
    padding at all, so padding here is the reader's job, not evidence about the terminal. Each
    character is kept as-is: `<BANNER>` stays eight characters, `▸` stays one.
    """
    try:
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
    except OSError as exc:
        raise ScreenshotError("cannot read grid %r: %s" % (path, exc)) from exc
    lines = text.split("\n")
    if lines and lines[-1] == "":
        lines.pop()
    if not lines:
        raise ScreenshotError("grid %r is empty: a blank frame is not a capturable frame" % (path,))
    cells = []
    for line in lines[:rows]:
        row = list(line[:cols])
        row.extend([" "] * (cols - len(row)))
        cells.append(row)
    while len(cells) < rows:
        cells.append([" "] * cols)
    return cells


def load_attrs(path, theme, cols, rows):
    """Read `<step>.attrs.json` into `{(row, col): (fg_token, bg_token)}`.

    Every token is validated HERE as well as at paint time, so a malformed sidecar fails before a
    single pixel is drawn and the message names the cell it came from.
    """
    try:
        with open(path, encoding="utf-8") as handle:
            data = json.load(handle)
    except OSError as exc:
        raise ScreenshotError("cannot read attrs %r: %s" % (path, exc)) from exc
    except ValueError as exc:
        raise ScreenshotError("attrs %r is not JSON: %s" % (path, exc)) from exc
    if not isinstance(data, dict):
        raise ScreenshotError(
            "attrs %r is a %s, expected an object keyed by row" % (path, type(data).__name__)
        )
    out = {}
    for row_key, painted in data.items():
        try:
            y = int(row_key)
        except (TypeError, ValueError):
            raise ScreenshotError(
                "attrs %r has a non-integer row key %r" % (path, row_key)
            ) from None
        if not 0 <= y < rows:
            raise ScreenshotError(
                "attrs %r paints row %d but the grid is %d row(s) tall: the sidecar and the grid "
                "are not the same frame" % (path, y, rows)
            )
        if not isinstance(painted, dict):
            raise ScreenshotError(
                "attrs %r row %r is a %s, expected an object keyed by column"
                % (path, row_key, type(painted).__name__)
            )
        for col_key, pair in painted.items():
            try:
                x = int(col_key)
            except (TypeError, ValueError):
                raise ScreenshotError(
                    "attrs %r row %r has a non-integer column key %r" % (path, row_key, col_key)
                ) from None
            if not 0 <= x < cols:
                raise ScreenshotError(
                    "attrs %r paints column %d but the grid is %d column(s) wide: the sidecar and "
                    "the grid are not the same frame" % (path, x, cols)
                )
            if not isinstance(pair, (list, tuple)) or len(pair) != 2:
                raise ScreenshotError(
                    "attrs %r cell (%d, %d) is %r, expected [fg, bg]" % (path, y, x, pair)
                )
            where = "%s cell (%d, %d)" % (path, y, x)
            resolve_colour(pair[0], theme, "fg", where)
            resolve_colour(pair[1], theme, "bg", where)
            out[(y, x)] = (pair[0], pair[1])
    return out


# --- the font, and the tofu guard -------------------------------------------------------------
def load_font(size):
    for path in FONT_CANDIDATES:
        if os.path.exists(path):
            try:
                return ImageFont.truetype(path, size), path
            except OSError as exc:  # pragma: no cover - a broken font file
                raise ScreenshotError("cannot load font %r at %dpt: %s" % (path, size, exc)) from exc
    raise ScreenshotError(
        "no DejaVu Sans Mono found; looked for %r (apt-get install fonts-dejavu-core). A "
        "fallback font would silently change every advance width and therefore every image"
        % (FONT_CANDIDATES,)
    )


def glyph_signature(font, char, cell_w, cell_h):
    """The bitmap of one character on a canvas large enough that nothing can be clipped."""
    probe = Image.new("L", (cell_w * 3, cell_h * 3), 0)
    ImageDraw.Draw(probe).text((cell_w, cell_h), char, font=font, fill=255, anchor="la")
    return probe.tobytes()


def notdef_signature(font, cell_w, cell_h):
    """The `.notdef` (tofu) bitmap, taken from codepoints the font is known not to have."""
    signatures = [glyph_signature(font, probe, cell_w, cell_h) for probe in NOTDEF_PROBES]
    if any(not sig.strip(b"\x00") for sig in signatures):
        raise ScreenshotError(
            "a .notdef probe rendered NO ink at all (probes %r), so a tofu glyph could not be "
            "told apart from a blank cell: refusing rather than reporting coverage it never "
            "checked" % (NOTDEF_PROBES,)
        )
    if len(set(signatures)) != 1:
        raise ScreenshotError(
            "the .notdef probes %r render DIFFERENT bitmaps: this font draws a real glyph for a "
            "codepoint used to detect missing glyphs, so the coverage check would be unsound"
            % (NOTDEF_PROBES,)
        )
    return signatures[0]


def assert_glyph_coverage(font, chars, cell_w, cell_h):
    """Fail loudly if any character in `chars` renders as the font's `.notdef` bitmap."""
    notdef = notdef_signature(font, cell_w, cell_h)
    missing = []
    for char in sorted(set(chars)):
        if char == " ":
            continue
        if glyph_signature(font, char, cell_w, cell_h) == notdef:
            missing.append(char)
    if missing:
        raise ScreenshotError(
            "the font renders %s as .notdef (tofu), so the image would show empty boxes where "
            "the frame has glyphs: %r. Install fonts-dejavu-core or drop the character from the "
            "caption"
            % (", ".join("U+%04X" % ord(char) for char in missing),
               "".join(missing))
        )


# --- measuring an image (used by --self-test and by callers) ----------------------------------
def colour_histogram(image, limit=1 << 22):
    """`[(count, rgb)]` over the image's pixels."""
    colours = image.convert("RGB").getcolors(maxcolors=limit)
    if colours is None:
        raise ScreenshotError(
            "more than %d distinct colours: this is not a text frame, it is photographic content"
            % (limit,)
        )
    return colours


def distinct_colour_count(image):
    return len(colour_histogram(image))


def painted_pixels(image, canvas):
    """Pixels that are not the canvas colour — the honest measure of "did anything get drawn"."""
    return sum(count for count, rgb in colour_histogram(image) if tuple(rgb) != tuple(canvas))


# --- wrapping and rendering ------------------------------------------------------------------
def wrap_caption(text, width):
    """Greedy word wrap at `width` characters (the caption font is monospace, so characters are
    the honest unit). Blank lines are dropped; a hard break keeps an over-long token on-canvas."""
    if not text:
        return []
    width = max(8, width)
    lines = []
    for paragraph in text.split("\n"):
        current = ""
        for word in paragraph.split(" "):
            while len(word) > width:
                if current:
                    lines.append(current)
                    current = ""
                lines.append(word[:width])
                word = word[width:]
            candidate = word if not current else current + " " + word
            if len(candidate) <= width:
                current = candidate
            else:
                lines.append(current)
                current = word
        lines.append(current)
    return [line for line in lines if line.strip()]


def cell_metrics(font):
    """The fixed cell box in pixels. Rounded, so the geometry does not depend on float drift."""
    cell_w = int(round(font.getlength("M")))
    ascent, descent = font.getmetrics()
    cell_h = ascent + descent
    if cell_w < 6 or cell_h < 8:
        raise ScreenshotError(
            "the font's cell box is %dx%d pixels, too small to read a grid in: the font is not "
            "the expected monospace face" % (cell_w, cell_h)
        )
    return cell_w, cell_h


def render_frame(cells, attrs, theme, caption, font_size=16, pad=10):
    """Render a text grid into a PIL image. Returns `(image, metadata)`.

    Order matters and is the only way the annotation looks right: canvas first, then the frames'
    own backgrounds as flat rectangles, then the glyphs, pasted through an antialiased mask so
    that a glyph on a band blends against the BAND and not against the page.
    """
    font, font_path = load_font(font_size)
    caption_font, _ = load_font(CAPTION_FONT_SIZE)
    cell_w, cell_h = cell_metrics(font)
    rows = len(cells)
    cols = len(cells[0]) if cells else 0
    body_w, body_h = cols * cell_w, rows * cell_h

    assert_glyph_coverage(font, "".join("".join(row) for row in cells), cell_w, cell_h)

    caption_char_w = max(1, int(round(caption_font.getlength("M"))))
    caption_lines = wrap_caption(caption, (body_w + 2 * pad) // caption_char_w)
    caption_ascent, caption_descent = caption_font.getmetrics()
    caption_line_h = caption_ascent + caption_descent + CAPTION_LEADING
    caption_block = (len(caption_lines) * caption_line_h + CAPTION_GAP) if caption_lines else 0

    width = body_w + 2 * pad
    height = pad + caption_block + body_h + pad
    canvas = CANVAS[theme]
    image = Image.new("RGB", (width, height), canvas)
    drawer = ImageDraw.Draw(image)
    body_top = pad + caption_block

    for (y, x), (fg_token, bg_token) in attrs.items():
        where = "cell (%d, %d)" % (y, x)
        background = resolve_colour(bg_token, theme, "bg", where)
        if background != canvas:
            drawer.rectangle(
                [pad + x * cell_w, body_top + y * cell_h,
                 pad + (x + 1) * cell_w - 1, body_top + (y + 1) * cell_h - 1],
                fill=background,
            )

    masks = {}
    for y, row in enumerate(cells):
        for x, char in enumerate(row):
            if char == " ":
                continue
            token, _ = attrs.get((y, x), ("default", "default"))
            foreground = resolve_colour(token, theme, "fg", "cell (%d, %d)" % (y, x))
            if foreground == canvas:
                continue
            entry = masks.get(foreground)
            if entry is None:
                mask = Image.new("L", (width, height), 0)
                entry = (mask, ImageDraw.Draw(mask))
                masks[foreground] = entry
            entry[1].text(
                (pad + x * cell_w, body_top + y * cell_h), char, font=font, fill=255, anchor="la"
            )
    for foreground, (mask, _) in masks.items():
        image.paste(foreground, (0, 0), mask)

    if caption_lines:
        for index, line in enumerate(caption_lines):
            drawer.text(
                (pad, pad + index * caption_line_h), line,
                font=caption_font, fill=CAPTION_FG[theme], anchor="la",
            )
        rule_y = pad + len(caption_lines) * caption_line_h + CAPTION_GAP // 2
        drawer.line([(pad, rule_y), (pad + body_w - 1, rule_y)], fill=CAPTION_FG[theme])

    metadata = {
        "kind": "frame",
        "theme": theme,
        "grid": [cols, rows],
        "cell": [cell_w, cell_h],
        "grid_px": [body_w, body_h],
        "pad": pad,
        "caption_lines": len(caption_lines),
        "caption_line_px": caption_line_h,
        "caption_block_px": caption_block,
        "caption": caption or "",
        "size_px": [width, height],
        "overhead_px": [width - body_w, height - body_h],
        "font": font_path,
        "font_size": font_size,
    }
    return image, metadata


def render_sheet(panels, title, theme, font_size=16, pad=10):
    """Stack already-captioned frames into one vertical contact sheet.

    Each panel keeps its own caption strip — that is where the provenance lives, and a sheet that
    re-labelled its panels would be a second, weaker claim about the same pixels. What the sheet
    adds is one place to look at the three together, which is the squint test.
    """
    if not panels:
        raise ScreenshotError("a sheet needs at least one panel")
    loaded = []
    for path in panels:
        if not os.path.exists(path):
            raise ScreenshotError("sheet panel %r does not exist" % (path,))
        image = Image.open(path)
        image.load()
        loaded.append((path, image.convert("RGB")))

    caption_font, _ = load_font(CAPTION_FONT_SIZE)
    caption_char_w = max(1, int(round(caption_font.getlength("M"))))
    caption_ascent, caption_descent = caption_font.getmetrics()
    caption_line_h = caption_ascent + caption_descent + CAPTION_LEADING

    widest = max(image.size[0] for _, image in loaded)
    title_lines = wrap_caption(title, (widest + 2 * pad) // caption_char_w)
    title_block = (len(title_lines) * caption_line_h + CAPTION_GAP) if title_lines else 0

    width = widest + 2 * pad
    height = pad + title_block + sum(image.size[1] for _, image in loaded)
    height += SHEET_GUTTER * (len(loaded) - 1) + pad
    canvas = CANVAS[theme]
    sheet = Image.new("RGB", (width, height), canvas)
    drawer = ImageDraw.Draw(sheet)

    for index, line in enumerate(title_lines):
        drawer.text(
            (pad, pad + index * caption_line_h), line,
            font=caption_font, fill=CAPTION_FG[theme], anchor="la",
        )
    if title_lines:
        rule_y = pad + len(title_lines) * caption_line_h + CAPTION_GAP // 2
        drawer.line([(pad, rule_y), (pad + widest - 1, rule_y)], fill=CAPTION_FG[theme])

    y = pad + title_block
    placed = []
    for path, image in loaded:
        sheet.paste(image, (pad, y))
        placed.append({"path": path, "size_px": list(image.size), "top": y})
        y += image.size[1] + SHEET_GUTTER

    metadata = {
        "kind": "sheet",
        "theme": theme,
        "size_px": [width, height],
        "pad": pad,
        "gutter_px": SHEET_GUTTER,
        "title_lines": len(title_lines),
        "title_line_px": caption_line_h,
        "title_block_px": title_block,
        "sheet_caption": title or "",
        "panels": placed,
    }
    return sheet, metadata


def save_png(image, out_path, metadata):
    """Write the PNG and its `<out>.json` geometry manifest. Returns `(bytes, metadata)`."""
    directory = os.path.dirname(os.path.abspath(out_path))
    if directory and not os.path.isdir(directory):
        os.makedirs(directory, exist_ok=True)
    try:
        image.save(out_path, format="PNG")
    except OSError as exc:
        raise ScreenshotError("cannot write %r: %s" % (out_path, exc)) from exc
    size = os.path.getsize(out_path)
    if size == 0:
        raise ScreenshotError("%r was written as zero bytes" % (out_path,))
    metadata = dict(metadata)
    metadata["out"] = out_path
    metadata["bytes"] = size
    with open(out_path + ".json", "w", encoding="utf-8") as handle:
        json.dump(metadata, handle, indent=2, sort_keys=True)
        handle.write("\n")
    return size, metadata


def report(prefix, metadata):
    """One trace line per image, naming the geometry that was actually written."""
    if metadata["kind"] == "sheet":
        print(
            "%s %s %dx%d theme=%s panels=%d pad=%d bytes=%d"
            % (prefix, metadata["out"], metadata["size_px"][0], metadata["size_px"][1],
               metadata["theme"], len(metadata["panels"]), metadata["pad"], metadata["bytes"])
        )
        return
    print(
        "%s %s %dx%d theme=%s grid=%dx%d cell=%dx%d pad=%d bytes=%d"
        % (prefix, metadata["out"], metadata["size_px"][0], metadata["size_px"][1],
           metadata["theme"], metadata["grid"][0], metadata["grid"][1],
           metadata["cell"][0], metadata["cell"][1], metadata["pad"], metadata["bytes"])
    )


# --- self-test -------------------------------------------------------------------------------
def self_test():
    """Pure Python. No PTY, no capture, no network — runnable in a bare CI venv with Pillow."""
    checks = []

    # (a) An unknown colour token must be refused, and the message must name the token.
    bad_tokens = ["#ff0000", "ff000", "red", "ff0000ff", "", "defaults", "0x303030"]
    for token in bad_tokens:
        try:
            resolve_colour(token, "dark", "fg", "self-test")
        except ScreenshotError as exc:
            if repr(token) not in str(exc):
                raise ScreenshotError(
                    "refusal for token %r does not name it: %s" % (token, exc)
                ) from None
        else:
            raise ScreenshotError("colour token %r was accepted; it must be refused" % (token,))
    if resolve_colour("default", "dark", "bg", "self-test") != CANVAS["dark"]:
        raise ScreenshotError("'default' as a bg did not resolve to the dark canvas")
    if resolve_colour("FF0000", "light", "fg", "self-test") != (255, 0, 0):
        raise ScreenshotError("an uppercase 6-hex token did not resolve to its colour")
    checks.append("(a) %d unknown colour token(s) refused, each naming its token; 'default' and "
                  "6-hex resolve" % len(bad_tokens))

    # (b) A blank grid is FLAT; a painted grid is not. This is the assertion that makes a
    #     one-colour screenshot impossible to ship as "the after image".
    blank_cells = [[" "] * 24 for _ in range(3)]
    painted_cells = [list("HELLO WORLD".ljust(24)), list(" ".ljust(24)), list(" ".ljust(24))]
    blank_image, blank_meta = render_frame(blank_cells, {}, "dark", None)
    painted_image, painted_meta = render_frame(painted_cells, {}, "dark", None)
    blank_colours = distinct_colour_count(blank_image)
    painted_colours = distinct_colour_count(painted_image)
    blank_painted = painted_pixels(blank_image, CANVAS["dark"])
    painted_painted = painted_pixels(painted_image, CANVAS["dark"])
    if blank_colours != 1:
        raise ScreenshotError(
            "a blank grid rendered %d distinct colours, expected the canvas alone (1)"
            % (blank_colours,)
        )
    if blank_painted != 0:
        raise ScreenshotError("a blank grid painted %d pixel(s), expected 0" % (blank_painted,))
    if painted_colours <= blank_colours or painted_painted <= blank_painted:
        raise ScreenshotError(
            "a painted grid is not measurably different from a blank one: %d colour(s)/%d px "
            "against %d colour(s)/%d px"
            % (painted_colours, painted_painted, blank_colours, blank_painted)
        )
    checks.append("(b) blank grid = %d colour / %d painted px (flat), painted grid = %d colours "
                  "/ %d px" % (blank_colours, blank_painted, painted_colours, painted_painted))

    # (c) Placeholder tokens must render as LITERAL text, not be swallowed by the reader or the
    #     painter. The before fixture is full of them, so a masking bug here would quietly delete
    #     the very rows the before image exists to show.
    import tempfile

    token = "<BANNER>"
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False, encoding="utf-8") as handle:
        handle.write(token + "\n<HINTS>\n")
        token_path = handle.name
    try:
        token_cells = load_grid(token_path, 24, 3)
    finally:
        os.unlink(token_path)
    if "".join(token_cells[0][: len(token)]) != token:
        raise ScreenshotError(
            "the reader altered the placeholder row: %r" % ("".join(token_cells[0]),)
        )
    if "".join(token_cells[1][: len("<HINTS>")]) != "<HINTS>":
        raise ScreenshotError(
            "the reader altered the second placeholder row: %r" % ("".join(token_cells[1]),)
        )
    token_image, _ = render_frame(token_cells, {}, "dark", None)
    spaces_image, _ = render_frame([[" "] * 24 for _ in range(3)], {}, "dark", None)
    token_painted = painted_pixels(token_image, CANVAS["dark"])
    if token_painted <= painted_pixels(spaces_image, CANVAS["dark"]):
        raise ScreenshotError(
            "%r painted no pixels, so it was swallowed rather than drawn" % (token,)
        )
    checks.append("(c) %r and %r survive as literal text and paint %d px (a same-size blank row "
                  "paints 0)" % (token, "<HINTS>", token_painted))

    # (d) The attrs path must reach the pixels — a renderer that quietly ignored the sidecar would
    #     produce a mono image that still passed (b) and (c).
    atlas_cells = [list("AB"), list("  ")]
    plain_image, _ = render_frame(atlas_cells, {}, "dark", None)
    tinted_image, _ = render_frame(atlas_cells, {(0, 0): ("ff0000", "00ff00")}, "dark", None)
    tinted = {tuple(rgb) for _, rgb in colour_histogram(tinted_image)}
    plain = {tuple(rgb) for _, rgb in colour_histogram(plain_image)}
    if (255, 0, 0) not in tinted:
        raise ScreenshotError("an attrs fg of 'ff0000' never reached the image's pixels")
    if (0, 255, 0) not in tinted:
        raise ScreenshotError("an attrs bg of '00ff00' never reached the image's pixels")
    if (0, 255, 0) in plain:
        raise ScreenshotError(
            "the attrs-free render carries a '00ff00' pixel, so the two renders differ for some "
            "reason other than the sidecar"
        )
    checks.append("(d) attrs reach the pixels: fg 'ff0000' present in the tinted render and "
                  "absent from the untinted one")

    # (e) The tofu detector itself: it must FIRE on a codepoint the font cannot have, and PASS on
    #     the glyph set these grids actually carry. A detector that never fails is decoration.
    font, font_path = load_font(16)
    cell_w, cell_h = cell_metrics(font)
    try:
        assert_glyph_coverage(font, "\U0010FFFD", cell_w, cell_h)
    except ScreenshotError as exc:
        if "U+10FFFD" not in str(exc):
            raise ScreenshotError(
                "the tofu detector fired but named the wrong codepoint: %s" % (exc,)
            ) from None
    else:
        raise ScreenshotError(
            "the tofu detector accepted U+10FFFD, which DejaVu Sans Mono does not have, so a "
            "missing glyph in a grid would render as a plausible empty box"
        )
    assert_glyph_coverage(font, MEASURED_GLYPHS, cell_w, cell_h)
    checks.append("(e) tofu detector refuses U+10FFFD and accepts the measured glyph set %r from "
                  "%s" % (MEASURED_GLYPHS, font_path))

    for line in checks:
        print("SELF-TEST: " + line)
    print("SELF-TEST OK: 5/5 checks passed (no PTY, no capture, no network)")
    return 0


# --- CLI -------------------------------------------------------------------------------------
def build_parser():
    parser = argparse.ArgumentParser(
        prog="tui_screenshot.py",
        description="Render a pyte text grid (+ optional colour sidecar) into a PNG (#319).",
    )
    parser.add_argument("--grid", metavar="PATH", help="the text grid (one line per terminal row)")
    parser.add_argument("--attrs", metavar="PATH", help="the sparse colour sidecar, if the grid has one")
    parser.add_argument("--out", metavar="PATH", help="the PNG to write")
    parser.add_argument("--cols", type=int, default=160, metavar="N")
    parser.add_argument("--rows", type=int, default=40, metavar="N")
    parser.add_argument("--theme", choices=THEMES, default="dark")
    parser.add_argument("--caption", metavar="TEXT", help="label strip drawn above the frame")
    parser.add_argument("--font-size", type=int, default=16, metavar="PT")
    parser.add_argument("--pad", type=int, default=10, metavar="PX")
    parser.add_argument("--sheet", metavar="PATH", help="stack --panels into one sheet at this path")
    parser.add_argument("--panels", nargs="+", metavar="PNG", help="already-captioned frames to stack")
    parser.add_argument("--sheet-caption", metavar="TEXT", help="title strip for the sheet")
    parser.add_argument("--self-test", action="store_true", dest="self_test")
    return parser


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.self_test:
            return self_test()
        if args.cols <= 0 or args.rows <= 0 or args.pad < 0 or args.font_size < 4:
            raise ScreenshotError(
                "geometry %dx%d, pad %d, font %dpt is not a renderable frame"
                % (args.cols, args.rows, args.pad, args.font_size)
            )
        if args.sheet or args.panels:
            if not (args.sheet and args.panels):
                raise ScreenshotError("--sheet and --panels go together: one sheet, its panels")
            if args.grid:
                raise ScreenshotError(
                    "--grid and --sheet are different modes: render the frames first, then stack "
                    "them"
                )
            image, metadata = render_sheet(
                args.panels, args.sheet_caption, args.theme, args.font_size, args.pad
            )
            size, metadata = save_png(image, args.sheet, metadata)
            report("SHEET", metadata)
            return 0
        if not (args.grid and args.out):
            raise ScreenshotError("--grid and --out are required unless --self-test or --sheet")
        cells = load_grid(args.grid, args.cols, args.rows)
        attrs = load_attrs(args.attrs, args.theme, args.cols, args.rows) if args.attrs else {}
        image, metadata = render_frame(
            cells, attrs, args.theme, args.caption, args.font_size, args.pad
        )
        metadata["grid_path"] = args.grid
        metadata["attrs_path"] = args.attrs
        metadata["attrs_cells"] = len(attrs)
        size, metadata = save_png(image, args.out, metadata)
        report("RENDER", metadata)
        print(
            "RENDER %s: %d painted cell(s) from the sidecar, %d distinct colour(s)"
            % (args.out, len(attrs), distinct_colour_count(image))
        )
        return 0
    except ScreenshotError as exc:
        sys.stderr.write("REFUSED: %s\n" % (exc,))
        return 2


if __name__ == "__main__":
    sys.exit(main())
