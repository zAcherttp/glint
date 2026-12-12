//! Display pixels -> terminal cells (glyph + fg + bg).

use crate::math::{smoothstep, V3};
use crate::scene::{ColorDepth, Dither, Mode, RenderCfg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
}

impl Cell {
    pub const BLANK: Cell = Cell { ch: ' ', fg: [0; 3], bg: [0; 3] };
    /// Whether the fg colour is visible for this glyph.
    pub fn uses_fg(&self) -> bool {
        self.ch != ' ' && self.ch != '\u{2800}'
    }
}

/// Pixels per cell (x, y) and pixel aspect (h/w) for a mode.
pub fn cell_pixels(mode: Mode) -> (usize, usize, f32) {
    match mode {
        Mode::Half => (1, 2, 1.0),
        Mode::Quad => (2, 2, 2.0),
        Mode::Braille | Mode::Halftone | Mode::Sixel | Mode::Kitty => (2, 4, 1.0),
        Mode::Ascii => (1, 1, 2.0),
        Mode::Shape => (2, 3, 4.0 / 3.0),
    }
}

const BAYER4: [[f32; 4]; 4] =
    [[0.0, 8.0, 2.0, 10.0], [12.0, 4.0, 14.0, 6.0], [3.0, 11.0, 1.0, 9.0], [15.0, 7.0, 13.0, 5.0]];

#[inline]
fn bayer(x: usize, y: usize) -> f32 {
    (BAYER4[y & 3][x & 3] + 0.5) / 16.0
}

/// Clustered-dot halftone threshold at dot coordinates, rotated screen.
#[inline]
fn halftone(x: usize, y: usize, angle: f32, cell: f32) -> f32 {
    let (s, c) = angle.to_radians().sin_cos();
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let u = (fx * c - fy * s) / cell;
    let v = (fx * s + fy * c) / cell;
    let (du, dv) = (u - u.floor() - 0.5, v - v.floor() - 0.5);
    // distance from cell centre, normalised so the corner (0.707) maps to ~1
    ((du * du + dv * dv).sqrt() / std::f32::consts::FRAC_1_SQRT_2).clamp(0.0, 1.0) * 0.96 + 0.02
}

const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

const ANSI16: [[u8; 3]; 16] = [
    [0, 0, 0],
    [205, 49, 49],
    [13, 188, 121],
    [229, 229, 16],
    [36, 114, 200],
    [188, 63, 188],
    [17, 168, 205],
    [229, 229, 229],
    [102, 102, 102],
    [241, 76, 76],
    [35, 209, 139],
    [245, 245, 67],
    [59, 142, 234],
    [214, 112, 214],
    [41, 184, 219],
    [255, 255, 255],
];

fn d2(a: [u8; 3], b: [u8; 3]) -> i32 {
    let (r, g, bb) = (a[0] as i32 - b[0] as i32, a[1] as i32 - b[1] as i32, a[2] as i32 - b[2] as i32);
    2 * r * r + 4 * g * g + 3 * bb * bb
}

pub fn index256(c: [u8; 3]) -> u8 {
    let near = |v: u8| -> usize {
        CUBE.iter().enumerate().min_by_key(|(_, &l)| (l as i32 - v as i32).abs()).map(|(i, _)| i).unwrap()
    };
    let (r, g, b) = (near(c[0]), near(c[1]), near(c[2]));
    let cube = [CUBE[r], CUBE[g], CUBE[b]];
    let avg = (c[0] as u32 + c[1] as u32 + c[2] as u32) / 3;
    let gi = (((avg as i32 - 8) / 10).clamp(0, 23)) as u8;
    let gv = 8 + 10 * gi;
    if d2(c, [gv, gv, gv]) < d2(c, cube) {
        232 + gi
    } else {
        16 + 36 * r as u8 + 6 * g as u8 + b as u8
    }
}

pub fn color256(i: u8) -> [u8; 3] {
    if i >= 232 {
        let g = 8 + 10 * (i - 232);
        [g, g, g]
    } else {
        let k = i - 16;
        [CUBE[(k / 36) as usize], CUBE[((k / 6) % 6) as usize], CUBE[(k % 6) as usize]]
    }
}

pub fn index16(c: [u8; 3]) -> u8 {
    (0..16).min_by_key(|&i| d2(c, ANSI16[i])).unwrap() as u8
}

pub fn color16(i: u8) -> [u8; 3] {
    ANSI16[i as usize]
}

/// Quantise to the colour depth; returns the actual displayed colour.
fn quant(c: V3, depth: ColorDepth, dither: f32) -> [u8; 3] {
    let spread = match depth {
        ColorDepth::True => 1.0,
        ColorDepth::C256 => 40.0,
        ColorDepth::C16 => 60.0,
    };
    let f = |x: f32| ((x * 255.0 + (dither - 0.5) * spread).round()).clamp(0.0, 255.0) as u8;
    let c8 = [f(c.x), f(c.y), f(c.z)];
    match depth {
        ColorDepth::True => c8,
        ColorDepth::C256 => color256(index256(c8)),
        ColorDepth::C16 => color16(index16(c8)),
    }
}

pub struct Glypher {
    pub cols: usize,
    pub rows: usize,
}

impl Glypher {
    /// `src` is the display buffer at (sw, sh); it is resampled to the mode's pixel grid.
    #[allow(clippy::needless_range_loop)]
    pub fn build(&self, src: &[V3], sw: usize, sh: usize, cfg: &RenderCfg, bg: V3, out: &mut Vec<Cell>) {
        let (px, py, _) = cell_pixels(cfg.mode);
        let (gw, gh) = (self.cols * px, self.rows * py);
        let sample = |x: usize, y: usize| -> V3 {
            if sw == gw && sh == gh {
                return src[y * sw + x];
            }
            let fx = ((x as f32 + 0.5) * sw as f32 / gw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let fy = ((y as f32 + 0.5) * sh as f32 / gh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
            let (x0, y0) = (fx as usize, fy as usize);
            let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
            let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
            let a = src[y0 * sw + x0].lerp(src[y0 * sw + x1], tx);
            let b = src[y1 * sw + x0].lerp(src[y1 * sw + x1], tx);
            a.lerp(b, ty)
        };
        // continuous sample in grid pixel units (0..gw, 0..gh), bilinear on the source
        let at = |gx: f32, gy: f32| -> V3 {
            let fx = (gx * sw as f32 / gw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let fy = (gy * sh as f32 / gh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
            let (x0, y0) = (fx as usize, fy as usize);
            let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
            let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
            src[y0 * sw + x0].lerp(src[y0 * sw + x1], tx).lerp(src[y1 * sw + x0].lerp(src[y1 * sw + x1], tx), ty)
        };
        let depth = cfg.color;
        let bg8 = quant(bg, depth, 0.5);
        // shape mode works on lightness: computed once per source pixel, then sampled as a scalar
        let bl = bg.luma();
        let lum: Vec<f32> = if cfg.mode == Mode::Shape {
            let mut l = vec![0.0f32; src.len()];
            crate::render::par_rows(&mut l, sw, |y, row| {
                for (o, c) in row.iter_mut().zip(&src[y * sw..]) {
                    *o = ((c.luma() - bl) / (1.0 - bl)).clamp(0.0, 1.0).powf(0.8);
                }
            });
            l
        } else {
            Vec::new()
        };
        let atl = |gx: f32, gy: f32| -> f32 {
            let fx = (gx * sw as f32 / gw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let fy = (gy * sh as f32 / gh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
            let (x0, y0) = (fx as usize, fy as usize);
            let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
            let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
            let (a, b) = (lum[y0 * sw + x0], lum[y0 * sw + x1]);
            let (c, d) = (lum[y1 * sw + x0], lum[y1 * sw + x1]);
            let top = a + (b - a) * tx;
            top + (c + (d - c) * tx - top) * ty
        };
        // threshold for the brightness `levels` (and ASCII ramp) dither
        let dith = |x: usize, y: usize| match cfg.dither {
            Dither::Bayer => bayer(x, y),
            Dither::Halftone => halftone(x, y, cfg.halftone_angle, cfg.halftone_cell),
            Dither::None => 0.5,
        };
        let shape_cell = |cx: usize, cy: usize, cache: &mut ShapeCache| -> Cell {
            // after alexharri.com/blog/ascii-rendering: lightness in six staggered circles,
            // contrast-enhanced, then the glyph whose coverage vector is nearest
            let r = crate::shapes::SHAPE_RADIUS * 0.55;
            let (dx, dy) = (r * 2.0, r * 1.5);
            let mut v = [0.0f32; 6];
            for (k, &(u, w)) in crate::shapes::SHAPE_CIRCLES.iter().enumerate() {
                let (gx, gy) = ((cx as f32 + u) * 2.0, (cy as f32 + w) * 3.0);
                v[k] = (atl(gx, gy) * 2.0 + atl(gx - dx, gy) + atl(gx + dx, gy) + atl(gx, gy - dy) + atl(gx, gy + dy))
                    * (1.0 / 6.0);
            }
            // flat light (no shape inside the cell, none at its edges): the brightness ramp reads
            // better than the narrow glyphs whose coverage happens to be even
            let (lo, hi) = v.iter().fold((1.0f32, 0.0f32), |(a, b), &x| (a.min(x), b.max(x)));
            let mean = v.iter().sum::<f32>() / 6.0;
            let flat = cfg.shape_flat > 0.0 && hi - lo < cfg.shape_flat * hi.max(0.05);
            // directional contrast: a circle next to brighter light just outside the cell is
            // crushed, so the glyph hugs the edge instead of straddling it
            if cfg.shape_edges > 1.0 {
                let ext: [f32; 10] = std::array::from_fn(|j| {
                    let (u, w) = SHAPE_OUTER[j];
                    atl((cx as f32 + u) * 2.0, (cy as f32 + w) * 3.0)
                });
                let e = cfg.shape_edges;
                for (k, x) in v.iter_mut().enumerate() {
                    let mx = SHAPE_AFFECT[k].iter().fold(*x, |a, &j| a.max(ext[j as usize]));
                    *x = crush(*x, mx, e);
                }
            }
            let m = v.iter().fold(0.0f32, |a, &b| a.max(b));
            if m > 1e-4 && cfg.shape_contrast > 1.0 {
                for x in v.iter_mut() {
                    *x = crush(*x, m, cfg.shape_contrast);
                }
            }
            let ch = if m < 0.02 {
                ' '
            } else if flat {
                let ramp = &cfg.ramp;
                ramp[((mean * (ramp.len() - 1) as f32).round() as usize).min(ramp.len() - 1)]
            } else {
                cache.get(&v)
            };
            if ch == ' ' {
                Cell { ch: ' ', fg: bg8, bg: bg8 }
            } else {
                let c = at(cx as f32 * 2.0 + 1.0, cy as f32 * 3.0 + 1.5);
                let ml = c.max_c().max(1e-4);
                let fg = quant(c * (1.0 / ml).min(3.0) * smoothstep(0.0, 0.3, m).max(0.4), depth, 0.5);
                Cell { ch, fg, bg: bg8 }
            }
        };
        if matches!(cfg.mode, Mode::Sixel | Mode::Kitty) {
            // pixel modes bypass cells: a half-block approximation keeps snapshots, `.cast` and stats working
            let mut c = cfg.clone();
            c.mode = Mode::Half;
            return self.build(src, sw, sh, &c, bg, out);
        }
        if cfg.mode == Mode::Shape {
            out.clear();
            out.resize(self.cols * self.rows, Cell { ch: ' ', fg: bg8, bg: bg8 });
            crate::render::par_rows(out, self.cols, |cy, row| {
                let mut cache = ShapeCache::default();
                for (cx, c) in row.iter_mut().enumerate() {
                    *c = shape_cell(cx, cy, &mut cache);
                }
            });
            return;
        }
        out.clear();
        out.reserve(self.cols * self.rows);
        for cy in 0..self.rows {
            for cx in 0..self.cols {
                let cell = match cfg.mode {
                    Mode::Half => {
                        let (t, b) = (sample(cx, cy * 2), sample(cx, cy * 2 + 1));
                        let (dt, db) = (dith(cx, cy * 2), dith(cx, cy * 2 + 1));
                        let (t, b) = (posterize(t, bg, cfg.levels, dt), posterize(b, bg, cfg.levels, db));
                        let tq = quant(t, depth, dt);
                        let bq = quant(b, depth, db);
                        if tq == bq {
                            Cell { ch: ' ', fg: tq, bg: bq }
                        } else {
                            Cell { ch: '\u{2580}', fg: tq, bg: bq }
                        }
                    }
                    Mode::Quad => {
                        let mut px = [V3::ZERO; 4];
                        for (k, p) in px.iter_mut().enumerate() {
                            let (x, y) = (cx * 2 + (k & 1), cy * 2 + (k >> 1));
                            *p = posterize(sample(x, y), bg, cfg.levels, dith(x, y));
                        }
                        let (mask, fg, bgc) = fit_quad(&px);
                        let (fq, bq) = (quant(fg, depth, 0.5), quant(bgc, depth, 0.5));
                        if mask == 0 || fq == bq {
                            Cell { ch: ' ', fg: bq, bg: bq }
                        } else {
                            Cell { ch: QUAD[mask as usize], fg: fq, bg: bq }
                        }
                    }
                    Mode::Braille => {
                        // two-colour cell: dots carry the brighter cluster, the cell background the darker
                        // one, so colour fills the whole cell and the dots add 2x4 detail
                        let mut px = [V3::ZERO; 8];
                        for (k, p) in px.iter_mut().enumerate() {
                            let (x, y) = (cx * 2 + (k & 1), cy * 4 + (k >> 1));
                            *p = posterize(sample(x, y), bg, cfg.levels, dith(x, y));
                        }
                        let (bits, fg, bgc) = fit_braille(&px);
                        let (fq, bq) = (quant(fg, depth, 0.5), quant(bgc, depth, 0.5));
                        if bits == 0 || fq == bq {
                            Cell { ch: ' ', fg: bq, bg: bq }
                        } else {
                            Cell { ch: char::from_u32(0x2800 + bits as u32).unwrap_or(' '), fg: fq, bg: bq }
                        }
                    }
                    Mode::Halftone => {
                        // braille dot bit layout: (col, row) -> bit
                        const BITS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
                        let mut bits = 0u8;
                        let mut on_sum = V3::ZERO;
                        let mut n_on = 0.0;
                        let mut all = 0.0;
                        let bgl = bg.luma();
                        for dy in 0..4 {
                            for dx in 0..2 {
                                let (x, y) = (cx * 2 + dx, cy * 4 + dy);
                                let c = sample(x, y);
                                // brightness above the background drives dot coverage
                                let l = ((c.luma() - bgl) / (1.0 - bgl)).clamp(0.0, 1.0);
                                all += l;
                                let thr = halftone(x, y, cfg.halftone_angle, cfg.halftone_cell);
                                // gamma lift so dark midtones still get some dots
                                if l.powf(0.75) > thr {
                                    bits |= BITS[dy][dx];
                                    on_sum += c;
                                    n_on += 1.0;
                                }
                            }
                        }
                        if bits == 0 {
                            Cell { ch: ' ', fg: bg8, bg: bg8 }
                        } else {
                            let mean = on_sum / n_on;
                            // dots are small: brighten so coverage * brightness ~ source brightness
                            let target = (all / 8.0) / (n_on / 8.0);
                            let ml = mean.luma().max(1e-4);
                            let gain = (target.max(ml) / ml).min(1.0 / mean.max_c().max(1e-4)).max(1.0);
                            let fg = quant(mean * gain.min(2.5), depth, 0.5);
                            Cell { ch: char::from_u32(0x2800 + bits as u32).unwrap_or(' '), fg, bg: bg8 }
                        }
                    }
                    Mode::Shape | Mode::Sixel | Mode::Kitty => unreachable!("handled above"),
                    Mode::Ascii => {
                        let ramp = &cfg.ramp;
                        let c = sample(cx, cy);
                        let l = ((c.luma() - bg.luma()) / (1.0 - bg.luma())).clamp(0.0, 1.0);
                        let k = ((l.powf(0.8) + (dith(cx, cy) - 0.5) / ramp.len() as f32) * (ramp.len() - 1) as f32)
                            .round()
                            .clamp(0.0, (ramp.len() - 1) as f32) as usize;
                        if ramp[k] == ' ' {
                            Cell { ch: ' ', fg: bg8, bg: bg8 }
                        } else {
                            let ml = c.max_c().max(1e-4);
                            let fg = quant(c * (1.0 / ml).min(3.0) * smoothstep(0.0, 0.3, l).max(0.4), depth, 0.5);
                            Cell { ch: ramp[k], fg, bg: bg8 }
                        }
                    }
                };
                out.push(cell);
            }
        }
    }
}

/// Ordered-dither posterize to `levels` steps per channel (0 or 1 = off). Gives the print-dither texture.
fn posterize(c: V3, bg: V3, levels: f32, d: f32) -> V3 {
    if levels < 2.0 {
        return c;
    }
    // dither brightness above the background only: flat backdrop stays flat, no coloured noise
    let v = (c - bg).max(V3::ZERO);
    let m = v.max_c();
    if m <= 1e-5 {
        return c;
    }
    let n = levels - 1.0;
    let q = ((m * n + d - 0.5).round() / n).clamp(0.0, 1.0);
    let out = if q <= m { v * (q / m) } else { v + V3::splat(q - m) * 0.5 + v * ((q - m) * 0.5 / m) };
    bg + out
}

/// Quadrant glyphs by mask: bit0 top-left, bit1 top-right, bit2 bottom-left, bit3 bottom-right.
pub const QUAD: [char; 16] = [' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█'];

/// Best two-colour split of 4 pixels (order TL, TR, BL, BR). Returns (mask, fg, bg).
fn fit_quad(px: &[V3; 4]) -> (u8, V3, V3) {
    let mean = (px[0] + px[1] + px[2] + px[3]) * 0.25;
    let mut best = (0u8, mean, mean, f32::MAX);
    // masks 1..=7 cover every split once (the rest are complements: same split, colours swapped)
    for mask in 1u8..=7 {
        let (mut a, mut na, mut b, mut nb) = (V3::ZERO, 0.0, V3::ZERO, 0.0);
        for (k, p) in px.iter().enumerate() {
            if mask & (1 << k) != 0 {
                a += *p;
                na += 1.0;
            } else {
                b += *p;
                nb += 1.0;
            }
        }
        let (a, b) = (a / na, b / nb);
        let err: f32 = px
            .iter()
            .enumerate()
            .map(|(k, p)| {
                let d = *p - if mask & (1 << k) != 0 { a } else { b };
                d.dot(d)
            })
            .sum();
        if err < best.3 {
            best = (mask, a, b, err);
        }
    }
    // a flat cell is cheaper to send as a space
    let flat: f32 = px.iter().map(|p| (*p - mean).dot(*p - mean)).sum();
    if flat < 1e-4 || best.3 >= flat * 0.98 {
        return (0, mean, mean);
    }
    // keep the darker colour as background so most cells share the backdrop
    let (mask, a, b) = (best.0, best.1, best.2);
    if a.luma() >= b.luma() {
        (mask, a, b)
    } else {
        (!mask & 0x0f, b, a)
    }
}

/// Two-colour fit of a 2x4 braille cell (pixels row-major: k & 1 = column, k >> 1 = row).
/// Returns (dot bits, dot colour, background colour); bits = 0 means "flat cell, use the background".
fn fit_braille(px: &[V3; 8]) -> (u8, V3, V3) {
    const BITS: [u8; 8] = [0x01, 0x08, 0x02, 0x10, 0x04, 0x20, 0x40, 0x80];
    let mean = px.iter().fold(V3::ZERO, |a, p| a + *p) * 0.125;
    // 2-means on luma, seeded at the mean
    let mut thr = mean.luma();
    let (mut hi, mut lo, mut bits) = (mean, mean, 0u8);
    for _ in 0..3 {
        let (mut sh, mut nh, mut sl, mut nl) = (V3::ZERO, 0.0, V3::ZERO, 0.0);
        bits = 0;
        for (k, p) in px.iter().enumerate() {
            if p.luma() > thr {
                sh += *p;
                nh += 1.0;
                bits |= BITS[k];
            } else {
                sl += *p;
                nl += 1.0;
            }
        }
        if nh == 0.0 || nl == 0.0 {
            return (0, mean, mean);
        }
        (hi, lo) = (sh / nh, sl / nl);
        thr = (hi.luma() + lo.luma()) * 0.5;
    }
    // low contrast: a flat cell keeps full colour fidelity (dots never cover the whole cell)
    if (hi - lo).max_c() < 0.04 {
        return (0, mean, mean);
    }
    (bits, hi, lo)
}

/// The default ASCII ramp.
pub const RAMP_STANDARD: &str = " .,:;i1tfLCG08@";
/// Ten steps, clean and fast.
pub const RAMP_SHORT: &str = " .:-=+*#%@";
/// The classic 70-step ramp (Paul Bourke), darkest first.
pub const RAMP_LONG: &str = " .'`^\",:;Il!i><~+_-?][}{1)(|\\/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$";
/// Unicode shade blocks.
pub const RAMP_BLOCKS: &str = " ░▒▓█";

/// An ASCII ramp by name: `standard`, `short`, `long` or `blocks`; anything else is `standard`.
pub fn ramp(name: &str) -> Vec<char> {
    match name {
        "short" => RAMP_SHORT,
        "long" => RAMP_LONG,
        "blocks" => RAMP_BLOCKS,
        _ => RAMP_STANDARD,
    }
    .chars()
    .collect()
}

/// A literal ramp (darkest first): at least two printable characters, else `None`.
pub fn ramp_literal(s: &str) -> Option<Vec<char>> {
    (s.chars().count() >= 2 && !s.chars().any(char::is_control)).then(|| s.chars().collect())
}

/// Rough ink coverage (0..1) of a character in a terminal font, for previews: shade blocks exactly, other
/// characters by their place in the 70-step ramp.
pub fn ink(ch: char) -> f32 {
    match ch {
        ' ' => 0.0,
        '░' => 0.25,
        '▒' => 0.5,
        '▓' => 0.75,
        '█' => 1.0,
        c => RAMP_LONG.chars().position(|r| r == c).map_or(0.45, |i| 0.08 + 0.5 * i as f32 / 69.0),
    }
}

/// The printable ASCII glyph whose (per-circle normalised) coverage is nearest to `v` (lightness 0..1).
pub fn shape_match(v: &[f32; 6]) -> char {
    static NORM: std::sync::OnceLock<Vec<(char, [f32; 6])>> = std::sync::OnceLock::new();
    let table = NORM.get_or_init(|| {
        let shapes = &crate::shapes::SHAPES;
        let mut mx = [1e-6f32; 6];
        for (_, s) in shapes {
            for k in 0..6 {
                mx[k] = mx[k].max(s[k]);
            }
        }
        shapes.iter().map(|(c, s)| (*c, std::array::from_fn(|k| s[k] / mx[k]))).collect()
    });
    let mut best = (' ', f32::MAX);
    for (c, s) in table {
        let d: f32 = (0..6).map(|k| (s[k] - v[k]) * (s[k] - v[k])).sum();
        if d < best.1 {
            best = (*c, d);
        }
    }
    best.0
}

/// Per-frame memo of [`shape_match`] on lightness quantised to 5 bits per circle (as in the article):
/// neighbouring cells repeat the same few vectors, so most lookups skip the 95-glyph search. Direct-mapped,
/// 4096 slots; a collision just recomputes.
struct ShapeCache {
    slots: Vec<(u32, char)>,
}

impl Default for ShapeCache {
    fn default() -> Self {
        ShapeCache { slots: vec![(u32::MAX, ' '); 4096] }
    }
}

impl ShapeCache {
    fn get(&mut self, v: &[f32; 6]) -> char {
        let q: [u32; 6] = std::array::from_fn(|k| ((v[k] * 32.0) as u32).min(31));
        let key = q.iter().fold(0u32, |a, &x| a << 5 | x);
        let slot = &mut self.slots[(key.wrapping_mul(0x9E37_79B1) >> 20) as usize];
        if slot.0 != key {
            *slot = (key, shape_match(&std::array::from_fn(|k| (q[k] as f32 + 0.5) / 32.0)));
        }
        slot.1
    }
}

/// Shape mode's outer sampling points (cell units), just outside the cell: above, left, right and below.
const SHAPE_OUTER: [(f32, f32); 10] = [
    (0.27, -0.1),
    (0.73, -0.15),
    (-0.2, 0.25),
    (1.2, 0.17),
    (-0.2, 0.54),
    (1.2, 0.46),
    (-0.2, 0.83),
    (1.2, 0.75),
    (0.27, 1.15),
    (0.73, 1.1),
];

/// Which outer points bear on each inner circle (the article's widened mapping).
const SHAPE_AFFECT: [&[u8]; 6] = [&[0, 1, 2, 4], &[0, 1, 3, 5], &[2, 4, 6], &[3, 5, 7], &[4, 6, 8, 9], &[5, 7, 8, 9]];

/// `m * (x / m)^e`: pull `x` down relative to the reference `m` (squares and cubes skip `powf`).
#[inline]
fn crush(x: f32, m: f32, e: f32) -> f32 {
    if m <= 1e-4 {
        return x;
    }
    let t = x / m;
    m * match e {
        2.0 => t * t,
        3.0 => t * t * t,
        _ => t.powf(e),
    }
}
