#!/usr/bin/env python3
"""Generate the #809 startup wordmark renditions.

The operator's decision (issue #809, note 42656) replaced the 28-row `toxic` brush art with this
4-row, 16-cell braille wordmark: "jack" in DejaVu Sans Regular, 2-dot minimum stroke so the `j`
matches the other letters. The art is generated ONCE and committed — the renderer never shapes a
font. Each rendition is the SAME grid, so a fallback never spells a different logo.

Colour is per ROW, top to bottom along the approved acid ramp, as literal 256-colour indices
(226 / 154 / 82 / 40). The 16-colour file collapses that to bright yellow, bright green, green,
green; the mono file carries no colour at all.

Run: python3 crates/jack-tui/assets/wordmark.gen.py
"""

import io
import os

# The approved art, verbatim from note 42656. Every row is exactly 16 cells.
ROWS = [
    " \u2830\u2806         \u28f6   ",
    " \u28b8\u2847\u2888\u28c9\u28d9\u2866\u2880\u287e\u2809\u2809 \u28ff\u2874\u280b ",
    " \u28b8\u2847\u28bb\u28e5\u2874\u28cf\u2808\u28b7\u28e4\u28e4 \u28ff\u2819\u28a6\u2840",
    "\u2820\u281e\u2801             ",
]

WIDTH = 16
PRIMARY = [226, 154, 82, 40]
FALLBACK16 = [11, 10, 2, 2]

HEADER = """\
;; jack — the startup wordmark (#809). GENERATED; do not hand-edit — edit wordmark.gen.py.
;; PROVENANCE: ORIGINAL art for Jack, chosen by the operator from live demos (#809 note 42656):
;; the word "jack", DejaVu Sans Regular, braille 2-dot minimum stroke. No existing logo traced.
;; Braille cells, 4 rows x 16 columns. The three renditions share this grid exactly.
;; Per-row colour, top to bottom along the approved acid ramp, as LITERAL 256-colour indices.
;; The asset is the PICTURE only: the -!- info rows are composed live at render time by
;; irc::banner_info, and the load animation is overlaid by the renderer, so neither is here.
"""


def art_row(row, colour, sixteen):
    """One row: every non-space cell carried by the row's colour escape."""
    out = []
    for ch in row:
        if ch == " ":
            out.append(" ")
            continue
        code = f"38;5;{colour}"
        if sixteen:
            # The 16-colour file stores base ANSI indices; `parse` reads these as tokens.
            code = f"38;5;{colour}"
        out.append(f"\x1b[{code}m{ch}\x1b[0m")
    return "".join(out)


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    for name, colours, sixteen in (
        ("wordmark.ans", PRIMARY, False),
        ("wordmark.16.ans", FALLBACK16, True),
    ):
        body = "\n".join(art_row(r, c, sixteen) for r, c in zip(ROWS, colours))
        with io.open(os.path.join(here, name), "w", encoding="utf-8", newline="\n") as f:
            f.write(HEADER + body + "\n")
    # Mono: the same grid with no escapes at all, so the terminal's own foreground draws it.
    with io.open(os.path.join(here, "wordmark.mono.ans"), "w", encoding="utf-8", newline="\n") as f:
        f.write(HEADER + "\n".join(ROWS) + "\n")
    for row in ROWS:
        assert len(row) == WIDTH, (row, len(row))


if __name__ == "__main__":
    main()
