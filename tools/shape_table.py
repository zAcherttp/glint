"""Regenerate crates/glint/src/shapes.rs: per-glyph ink coverage in shape mode's six sampling circles.

Needs Pillow and a monospace TTF (default: Cascadia Mono, SIL OFL 1.1). Only coverage numbers are written.
Usage: python tools/shape_table.py [font.ttf]
"""
import sys
from PIL import Image, ImageDraw, ImageFont

font = sys.argv[1] if len(sys.argv) > 1 else 'C:/Windows/Fonts/CascadiaMono.ttf'
f = ImageFont.truetype(font, 120)
asc, desc = f.getmetrics()
W, H = round(f.getlength('M')), asc + desc
# circle centres in cell units (u across, v down): left column lowered, right raised; radius in widths
C = [(0.27, 0.25), (0.73, 0.17), (0.27, 0.54), (0.73, 0.46), (0.27, 0.83), (0.73, 0.75)]
R = 0.30
rows = []
for code in range(32, 127):
    ch = chr(code)
    im = Image.new('L', (W, H), 0)
    ImageDraw.Draw(im).text((0, 0), ch, font=f, fill=255)
    px = im.load()
    v = []
    for (u, vv) in C:
        cx, cy, r = u * W, vv * H, R * W
        s = n = 0
        for y in range(int(cy - r), int(cy + r) + 1):
            for x in range(int(cx - r), int(cx + r) + 1):
                if 0 <= x < W and 0 <= y < H and (x + 0.5 - cx) ** 2 + (y + 0.5 - cy) ** 2 <= r * r:
                    s += px[x, y]
                    n += 1
        v.append(s / n / 255)
    rows.append((ch, v))
esc = lambda c: {"'": "\\'", "\\": "\\\\"}.get(c, c)
out = [
    '//! Glyph shape vectors for `shape` mode: the ink coverage of each printable ASCII character in six',
    '//! staggered sampling circles (see `SHAPE_CIRCLES`), measured once from Cascadia Mono (SIL OFL 1.1) at a 1:2',
    '//! cell. Only these coverage numbers are kept, no outlines. Regenerate with `tools/shape_table.py`.',
    '',
    '/// Circle centres in cell units (u across, v down) and radius in cell widths: left column lowered, right raised.',
    'pub const SHAPE_CIRCLES: [(f32, f32); 6] = [' + ', '.join(f'({u:.2}, {v:.2})' for u, v in C) + '];',
    f'pub const SHAPE_RADIUS: f32 = {R:.2};',
    '',
    '/// (character, coverage per circle, 0..1), space first.',
    'pub const SHAPES: [(char, [f32; 6]); 95] = [',
]
for ch, v in rows:
    out.append(f"    ('{esc(ch)}', [{', '.join(f'{x:.3}' for x in v)}]),")
out.append('];')
open('crates/glint/src/shapes.rs', 'w', newline='\n').write('\n'.join(out) + '\n')
