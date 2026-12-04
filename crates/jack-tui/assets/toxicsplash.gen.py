#!/usr/bin/env python3
"""ORIGINAL 'jack' splash v3: brush-script lowercase 'jack', acid-toxic slime. Half-block pixels."""
import math, random, pathlib

OUT = pathlib.Path(__file__).parent
rnd = random.Random(2026)
S = 1.5            # units -> pixels
SLANT = 0.32        # italic slant (px per px of height above baseline)
OX, OY = 4, 10      # pixel offset (headroom for slime)


def bez(p0, p1, p2, p3, n=24):
    out = []
    for i in range(n + 1):
        t = i / n
        a = (1 - t) ** 3; b = 3 * (1 - t) ** 2 * t; c = 3 * (1 - t) * t ** 2; d = t ** 3
        out.append((a * p0[0] + b * p1[0] + c * p2[0] + d * p3[0], a * p0[1] + b * p1[1] + c * p2[1] + d * p3[1]))
    return out


def arc(cx, cy, rx, ry, a0, a1, n=28):
    return [(cx + rx * math.cos(math.radians(a0 + (a1 - a0) * i / n)),
             cy + ry * math.sin(math.radians(a0 + (a1 - a0) * i / n))) for i in range(n + 1)]


# strokes in "units": baseline y=15, x-height y=6, ascender y=0, descender y=20
strokes = [
    bez((-1, 9), (1, 7), (3, 6), (5, 6)),                      # lead-in
    bez((5, 6), (5.3, 10), (5.4, 15), (5, 17.5)),             # j stem
    bez((5, 17.5), (4.4, 20.5), (0.5, 20.8), (-0.5, 18)),     # j descender hook
    arc(13, 10.6, 4.2, 4.4, -40, 330),                        # a bowl
    bez((17, 6.4), (17.2, 10), (17, 13), (17.2, 15)),         # a stem
    bez((17.2, 15), (18.5, 15.6), (20, 14.5), (21.5, 13)),    # a -> c connector
    arc(25.5, 10.8, 4.0, 4.3, 300, 55),                       # c (open right, drawn backwards)
    bez((27.8, 14.6), (29.5, 15.4), (31, 14.2), (32.2, 12.5)),# c -> k connector
    bez((32.6, -0.5), (32.3, 5), (32.4, 11), (32.2, 15.2)),   # k ascender
    bez((32.4, 11.2), (34.5, 8.5), (36.5, 7), (38, 6.2)),     # k arm
    bez((33.4, 10.4), (35.5, 12), (37, 14.5), (39.5, 15.2)),  # k leg + flick
    bez((39.5, 15.2), (40.5, 15.4), (41.5, 14.6), (42.5, 13.8)),
]
dot = (5.9, 2.4)


def topx(x, y):
    px = OX + x * S + (15 - y) * S * SLANT
    return px, OY + y * S


ink = {}
for st in strokes:
    for i, (x, y) in enumerate(st):
        ny = st[min(i + 1, len(st) - 1)][1] - st[max(i - 1, 0)][1]
        r = (1.2 if ny > 0 else 0.75) * S * (0.9 + 0.2 * rnd.random())   # pressure: down thick, up thin
        cx, cy = topx(x, y)
        for yy in range(int(cy - r - 1), int(cy + r + 2)):
            for xx in range(int(cx - r - 1), int(cx + r + 2)):
                if (xx - cx) ** 2 + (yy - cy) ** 2 <= r * r:
                    ink[(xx, yy)] = True
dcx, dcy = topx(*dot)
for yy in range(int(dcy - 3), int(dcy + 4)):
    for xx in range(int(dcx - 3), int(dcx + 4)):
        if (xx - dcx) ** 2 + (yy - dcy) ** 2 <= 5.5:
            ink[(xx, yy)] = True

W = max(x for x, _ in ink) + 6
BASE = int(OY + 15 * S)
H = max(y for _, y in ink) + 16
px = {}

# glow halo (toxic haze) and shadow
for (x, y) in ink:
    for dx in range(-2, 3):
        for dy in range(-2, 3):
            p = (x + dx, y + dy)
            if p not in ink and p not in px:
                px[p] = 22 if abs(dx) + abs(dy) <= 2 else None
    p = (x + 2, y + 2)
    if p not in ink: px[p] = 233
px = {k: v for k, v in px.items() if v is not None}

# acid body: lit edge yellow-lime, core neon green, lower shade deep green, bubbly specks
for (x, y) in ink:
    up, lf = (x, y - 1) in ink, (x - 1, y) in ink
    dn, rt = (x, y + 1) in ink, (x + 1, y) in ink
    t = (y - OY) / (22 * S)
    core = [190, 154, 118, 118, 82, 46, 40][min(6, max(0, int(t * 7)))]
    if not up or not lf: col = 226 if rnd.random() < 0.7 else 230
    elif not dn or not rt: col = 28
    else:
        col = core
        if rnd.random() < 0.10: col = rnd.choice([226, 191, 155])     # fizz
        if rnd.random() < 0.03: col = 22                              # pocks
    px[(x, y)] = col

# slime crowns on every upward surface
for (x, y) in list(ink):
    if (x, y - 1) not in ink and rnd.random() < 0.28:
        h = rnd.choice([1, 2, 2, 3, 4, 5])
        for k in range(1, h + 1):
            p = (x, y - k)
            if p not in ink:
                px[p] = [118, 154, 190, 226, 230][min(k - 1, 4)]

# heavy drips from every downward surface, ending in beads
for (x, y) in list(ink):
    if (x, y + 1) not in ink and rnd.random() < 0.22:
        n = rnd.choice([2, 3, 4, 5, 6, 8, 10, 12])
        for k in range(1, n + 1):
            px[(x, y + k)] = [46, 40, 40, 34, 34, 28, 28, 22][min(k - 1, 7)]
        px[(x, y + n + 1)] = 118; px[(x, y + n + 2)] = 34
        if rnd.random() < 0.5: px[(x + 1, y + n + 1)] = 40
        if rnd.random() < 0.6: px[(x, y + n)] = 191                       # glint

# toxic puddle along the bottom
pud = H - 3
for x in range(2, W - 2):
    if rnd.random() < 0.8:
        px[(x, pud)] = rnd.choice([22, 28, 34])
        if rnd.random() < 0.35: px[(x, pud - 1)] = rnd.choice([40, 46, 82])

bubbles = {(rnd.randrange(1, W - 1), rnd.randrange(0, (H - 1) // 2)) for _ in range(16)}


def fg(n): return f"\x1b[38;5;{n}m"
def bg(n): return f"\x1b[48;5;{n}m"
RST = "\x1b[0m"

# The cell plan is built ONCE, in the order the emitter used to draw, so the random stream (and
# therefore the primary bytes) is unchanged. Three renditions are then emitted from that one plan:
# a fallback that spelled the wordmark differently would be a different logo.
plan = []
for cy in range((H + 1) // 2):
    row = []
    for x in range(W):
        top, bot = px.get((x, 2 * cy)), px.get((x, 2 * cy + 1))
        if top is None and bot is None:
            if (x, cy) in bubbles:
                row.append(("bubble", rnd.choice([118, 154, 190, 82]),
                            rnd.choice(["°", "o", "∘", "·"])))
            else:
                row.append(("none",))
        elif bot is None: row.append(("up", top))
        elif top is None: row.append(("down", bot))
        elif top == bot: row.append(("full", top))
        else: row.append(("half", top, bot))
    plan.append(row)
while plan and all(c[0] == "none" for c in plan[-1]): plan.pop()

# 256-colour -> ANSI base set, by role: lit edge, body, shade, shadow, accents. Mono drops the hue
# for an attribute, so the lit/shaded separation survives without colour at all.
TO16 = {226: 11, 230: 11, 191: 11, 190: 11, 154: 10, 118: 10, 82: 10, 46: 10, 40: 2,
        34: 2, 28: 8, 22: 8, 233: 8, 240: 8, 244: 8, 117: 14, 229: 15}
def c16(n): return TO16.get(n, 15)
def lit(n): return 1 if c16(n) >= 9 else 2          # bright roles are lit, dark ones dim


def draw(row, mode):
    """One planned row in `mode`: '256', '16' or 'mono'."""
    out = [" "]   # the mark is inset one column, as drawn
    for cell in row:
        kind = cell[0]
        if kind == "none":
            out.append(" ")
            continue
        if kind == "bubble":
            n, g = cell[1], cell[2]
            if mode == "256": out.append(fg(n) + g + RST)
            elif mode == "16": out.append(fg(c16(n)) + g + RST)
            else: out.append(f"\x1b[{lit(n)}m" + g + RST)
            continue
        glyph = {"up": "▀", "down": "▄", "full": "█"}.get(kind, "▀")
        top = cell[1]
        bot = cell[2] if kind == "half" else None
        if mode == "256":
            out.append(fg(top) + (bg(bot) if bot is not None else "") + glyph + RST)
        elif mode == "16":
            out.append(fg(c16(top)) + (bg(c16(bot)) if bot is not None else "") + glyph + RST)
        else:
            # No colour: the TOP half carries the attribute, which is what `▀`/`▄` can still show.
            out.append(f"\x1b[{lit(top)}m" + glyph + RST)
    return "".join(out).rstrip()


def art(mode): return [draw(r, mode) for r in plan]


m, d = fg(118) + "-!-" + RST, fg(244)
info = (f"{m} {fg(190)}jack{RST} {d}0.2.x{RST} {fg(240)}·{RST} {fg(117)}DeepSeek-V4.1{RST} {fg(240)}·{RST} "
        f"{fg(229)}pptp-fix{RST}{d}·be749e4c{RST}\n"
        f"{m} {d}cwd{RST} /media/data/fun-noSync/dwork/KAIv2\n"
        f"{m} {d}type{RST} {fg(118)}/help{RST} {d}· shift+↓ watch agents · ctrl+t tasks{RST}")

HEAD256 = (
    ";; jack — the irc startup splash (#773). GENERATED; do not hand-edit — edit toxicsplash.gen.py.\n"
    ";; PROVENANCE: ORIGINAL art for Jack, designed for this issue (seed 2026), brush-script\n"
    ";; lowercase 'jack' in the ANSI/BBS idiom — no existing client's logo was traced or recoloured.\n"
    ";; Half-block pixels, 256-colour. The three renditions share this grid exactly.\n")
HEAD16 = (";; jack — the irc startup splash (#773), 16-COLOUR fallback of toxic.ans.\n"
          ";; GENERATED by toxicsplash.gen.py from the same grid: same glyphs, hue collapsed.\n")
HEADMONO = (";; jack — the irc startup splash (#773), MONO fallback of toxic.ans.\n"
            ";; GENERATED by toxicsplash.gen.py from the same grid: no colour, attributes only.\n")
for name, mode, head, tail in [
    ("toxic.ans", "256", HEAD256, info),
    ("toxic.16.ans", "16", HEAD16,
     info.replace(fg(190), fg(11)).replace(fg(244), fg(8)).replace(fg(240), fg(8))
         .replace(fg(117), fg(14)).replace(fg(229), fg(15)).replace(fg(118), fg(10))),
    ("toxic.mono.ans", "mono", HEADMONO,
     info.replace(fg(118) + "-!-" + RST, "\x1b[1m-!-" + RST)
         .replace(fg(190), "\x1b[1m").replace(fg(117), "\x1b[1m").replace(fg(229), "\x1b[1m")
         .replace(fg(118), "\x1b[1m").replace(fg(244), "\x1b[2m").replace(fg(240), "\x1b[2m")),
]:
    (OUT / name).write_text(head + "\n".join(art(mode)) + "\n\n" + tail + RST + "\n")
print("cols:", W + 1, "rows:", len(plan))
