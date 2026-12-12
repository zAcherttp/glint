//! Real-pixel output for terminals with a graphics protocol: DEC sixel (Windows Terminal, WezTerm, foot,
//! mlterm, xterm -ti vt340) and the kitty graphics protocol (kitty, WezTerm, Ghostty, Konsole). The frame is
//! the display buffer itself, no glyph approximation. Dependency-free.

/// Base64 (standard alphabet, padded).
pub fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { A[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { A[n as usize & 63] as char } else { '=' });
    }
    out
}

/// One kitty-protocol frame: the `w` x `h` RGB8 image `rgb`, shown over `cols` x `rows` cells at the cursor
/// (the terminal scales it). Image 1 / placement 1 are replaced each frame, so frames do not pile up.
/// Sent as PNG (`f=100`): filtered and deflated, a frame is 5-45% of raw RGB for ~1-2 ms of encoding.
pub fn kitty(rgb: &[u8], w: usize, h: usize, cols: usize, rows: usize) -> String {
    let b64 = base64(&crate::png::encode(rgb, w, h, 2));
    let mut out = String::with_capacity(b64.len() + b64.len() / 4096 * 16 + 96);
    let chunks: Vec<&str> = b64.as_bytes().chunks(4096).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
    for (k, c) in chunks.iter().enumerate() {
        let more = (k + 1 < chunks.len()) as u8;
        if k == 0 {
            out.push_str(&format!("\x1b_Ga=T,f=100,c={cols},r={rows},i=1,p=1,q=2,C=1,m={more};"));
        } else {
            out.push_str(&format!("\x1b_Gm={more};"));
        }
        out.push_str(c);
        out.push_str("\x1b\\");
    }
    out
}

const BAYER4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// A median-cut box: its colours, split score and split channel.
type CutBox = (Vec<(u16, u32)>, u64, u32);

/// An adaptive palette of at most `n` colours for 15-bit colours `bins` (value = pixel count): median cut,
/// splitting the box with the widest weighted channel range at its weighted median. Returns the palette and,
/// for every input colour, the box (= palette entry) it ended in.
fn median_cut(bins: &[(u16, u32)], n: usize) -> (Vec<[u8; 3]>, Vec<(u16, u8)>) {
    let ch = |c: u16, k: u32| ((c >> (10 - 5 * k)) & 31) as u8;
    // (entries, split score, channel)
    let stat = |b: &[(u16, u32)]| -> (u64, u32) {
        if b.len() < 2 {
            return (0, 0);
        }
        let pop: u64 = b.iter().map(|e| e.1 as u64).sum::<u64>().max(1);
        let mut best = (0u64, 0u32);
        for k in 0..3 {
            let (lo, hi) = b.iter().fold((31u8, 0u8), |(l, h), &(c, _)| (l.min(ch(c, k)), h.max(ch(c, k))));
            let s = (hi - lo) as u64 * pop;
            if s > best.0 {
                best = (s, k);
            }
        }
        best
    };
    let mut boxes: Vec<CutBox> = Vec::new();
    let s0 = stat(bins);
    boxes.push((bins.to_vec(), s0.0, s0.1));
    while boxes.len() < n {
        let Some(i) = (0..boxes.len()).filter(|&i| boxes[i].1 > 0).max_by_key(|&i| boxes[i].1) else { break };
        let (mut b, _, k) = boxes.swap_remove(i);
        b.sort_unstable_by_key(|e| ch(e.0, k));
        let total: u64 = b.iter().map(|e| e.1 as u64).sum();
        let (mut acc, mut cut) = (0u64, 1);
        for (j, e) in b.iter().enumerate() {
            acc += e.1 as u64;
            if acc * 2 >= total {
                cut = (j + 1).clamp(1, b.len() - 1);
                break;
            }
        }
        let rest = b.split_off(cut);
        let (sa, sb) = (stat(&b), stat(&rest));
        boxes.push((b, sa.0, sa.1));
        boxes.push((rest, sb.0, sb.1));
    }
    let mut map = Vec::with_capacity(bins.len());
    let pal = boxes
        .iter()
        .enumerate()
        .map(|(i, (b, _, _))| {
            map.extend(b.iter().map(|e| (e.0, i as u8)));
            let pop: u64 = b.iter().map(|e| e.1 as u64).sum::<u64>().max(1);
            std::array::from_fn(|k| {
                let s: u64 = b.iter().map(|e| ch(e.0, k as u32) as u64 * e.1 as u64).sum();
                ((s * 255 + pop * 31 / 2) / (pop * 31)) as u8
            })
        })
        .collect();
    (pal, map)
}

/// One sixel frame of the `w` x `h` RGB8 image, every pixel drawn as an `sx` x `sy` block. The palette is
/// fitted to the frame (median cut, up to 256 colours) after a light 4x4 ordered dither at 5 bits per
/// channel; each six-row band lists only the colours it uses, run-length coded.
pub fn sixel(rgb: &[u8], w: usize, h: usize, sx: usize, sy: usize) -> String {
    let (sx, sy) = (sx.max(1), sy.max(1));
    // dithered 15-bit colour per pixel, and its histogram
    let mut c15 = vec![0u16; w * h];
    let mut hist = vec![0u32; 1 << 15];
    for y in 0..h {
        for x in 0..w {
            let d = (BAYER4[y & 3][x & 3] as f32 + 0.5) / 16.0 - 0.5;
            let q = |v: u8| ((v as f32 / 255.0 * 31.0 + d).round().clamp(0.0, 31.0)) as u16;
            let p = &rgb[(y * w + x) * 3..];
            let c = q(p[0]) << 10 | q(p[1]) << 5 | q(p[2]);
            c15[y * w + x] = c;
            hist[c as usize] += 1;
        }
    }
    let bins: Vec<(u16, u32)> = hist.iter().enumerate().filter(|e| *e.1 > 0).map(|(c, &n)| (c as u16, n)).collect();
    let (pal, map) = median_cut(&bins, 256);
    let mut lut = vec![0u8; 1 << 15];
    for (c, i) in map {
        lut[c as usize] = i;
    }
    let idx: Vec<u8> = c15.iter().map(|&c| lut[c as usize]).collect();
    let (ow, oh) = (w * sx, h * sy);
    let mut out = String::with_capacity(ow * oh / 4);
    // P2=1: unset pixels keep what is there; raster attributes give 1:1 aspect and the size
    out.push_str(&format!("\x1bP0;1;0q\"1;1;{ow};{oh}"));
    for (i, p) in pal.iter().enumerate() {
        let c = |v: u8| (v as u32 * 100 + 127) / 255;
        out.push_str(&format!("#{i};2;{};{};{}", c(p[0]), c(p[1]), c(p[2])));
    }
    // per band: one pass sets six-bit columns per colour, then each used colour is emitted over its x range
    let mut bits = vec![0u8; 256 * w];
    let mut span = [(usize::MAX, 0usize); 256];
    let mut used: Vec<usize> = Vec::with_capacity(256);
    let push_run = |out: &mut String, ch: char, len: usize| {
        if len > 3 {
            use std::fmt::Write;
            let _ = write!(out, "!{len}{ch}");
        } else {
            (0..len).for_each(|_| out.push(ch));
        }
    };
    for band in 0..oh.div_ceil(6) {
        for &c in &used {
            bits[c * w..(c + 1) * w].fill(0);
            span[c] = (usize::MAX, 0);
        }
        used.clear();
        for (k, r) in (band * 6..(band * 6 + 6).min(oh)).enumerate() {
            let row = &idx[(r / sy) * w..(r / sy + 1) * w];
            for (x, &c) in row.iter().enumerate() {
                let c = c as usize;
                if span[c].0 == usize::MAX {
                    used.push(c);
                    span[c] = (x, x);
                }
                span[c] = (span[c].0.min(x), span[c].1.max(x));
                bits[c * w + x] |= 1 << k;
            }
        }
        for (n, &c) in used.iter().enumerate() {
            if n > 0 {
                out.push('$');
            }
            use std::fmt::Write;
            let _ = write!(out, "#{c}");
            let (x0, x1) = span[c];
            push_run(&mut out, '?', x0 * sx);
            let b = &bits[c * w..(c + 1) * w];
            let mut x = x0;
            while x <= x1 {
                let v = b[x];
                let mut m = 1;
                while x + m <= x1 && b[x + m] == v {
                    m += 1;
                }
                push_run(&mut out, (b'?' + v) as char, m * sx);
                x += m;
            }
        }
        out.push('-');
    }
    out.push_str("\x1b\\");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        for (i, o) in
            [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE=")]
        {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    /// Decode our own sixel stream back to palette indices and compare with the quantised input.
    #[test]
    fn sixel_round_trips() {
        let (w, h) = (13, 9);
        // few enough distinct colours (117 pixels) that the palette is near-exact
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i * 37 % 256) as u8, (i * 11 % 256) as u8, if i % 3 == 0 { 255 } else { 0 }])
            .collect();
        let s = sixel(&rgb, w, h, 2, 3);
        let body = &s[s.find('q').unwrap() + 1..s.len() - 2];
        let (ow, oh) = (w * 2, h * 3);
        let mut img = vec![u16::MAX; ow * oh];
        let mut pal = std::collections::HashMap::new();
        let (mut col, mut x, mut band) = (0u16, 0usize, 0usize);
        let b = body.as_bytes();
        let mut i = 0;
        let num = |i: &mut usize| {
            let s = *i;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
            body[s..*i].parse::<usize>().unwrap_or(0)
        };
        while i < b.len() {
            match b[i] {
                b'"' => {
                    i += 1;
                    for _ in 0..4 {
                        num(&mut i);
                        if i < b.len() && b[i] == b';' {
                            i += 1;
                        }
                    }
                }
                b'#' => {
                    i += 1;
                    col = num(&mut i) as u16;
                    if i < b.len() && b[i] == b';' {
                        let mut v = Vec::new();
                        while i < b.len() && b[i] == b';' {
                            i += 1;
                            v.push(num(&mut i));
                        }
                        let s = |p: usize| (p * 255 / 100) as u8;
                        pal.insert(col, [s(v[1]), s(v[2]), s(v[3])]);
                    }
                }
                b'$' => {
                    x = 0;
                    i += 1;
                }
                b'-' => {
                    x = 0;
                    band += 1;
                    i += 1;
                }
                c => {
                    let mut n = 1;
                    let mut c = c;
                    if c == b'!' {
                        i += 1;
                        n = num(&mut i);
                        c = b[i];
                    }
                    let v = c - b'?';
                    for _ in 0..n {
                        for k in 0..6 {
                            let y = band * 6 + k;
                            if v & (1 << k) != 0 && y < oh {
                                img[y * ow + x] = col;
                            }
                        }
                        x += 1;
                    }
                    i += 1;
                }
            }
        }
        assert!(img.iter().all(|&c| c != u16::MAX), "every output pixel set exactly by some colour");
        // pixel blocks are uniform and the colour is near the source
        for y in 0..h {
            for x in 0..w {
                let c = img[(y * 3) * ow + x * 2];
                for dy in 0..3 {
                    for dx in 0..2 {
                        assert_eq!(img[(y * 3 + dy) * ow + x * 2 + dx], c);
                    }
                }
                let p = &rgb[(y * w + x) * 3..];
                let q = pal[&c];
                for k in 0..3 {
                    assert!((q[k] as i32 - p[k] as i32).abs() <= 24, "({x},{y}) off: {q:?} vs {:?}", &p[..3]);
                }
            }
        }
    }
}
