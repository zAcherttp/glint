//! Minimal animated GIF writer: one global 255-colour palette + transparent index for unchanged pixels (median cut over all frames), LZW, looping.
//! Dependency-free, used by `glint record`.

use std::io::Write;
use std::path::Path;

/// Build a palette of up to 255 colours from RGB frames (median cut on a 5-bit histogram).
pub fn palette(frames: &[Vec<u8>]) -> Vec<[u8; 3]> {
    let mut hist = vec![0u32; 32 * 32 * 32];
    for f in frames {
        for p in f.chunks_exact(3) {
            hist[((p[0] as usize >> 3) << 10) | ((p[1] as usize >> 3) << 5) | (p[2] as usize >> 3)] += 1;
        }
    }
    let mut boxes: Vec<Vec<(u32, [u8; 3])>> = vec![hist
        .iter()
        .enumerate()
        .filter(|(_, &n)| n > 0)
        .map(|(i, &n)| (n, [((i >> 10) & 31) as u8, ((i >> 5) & 31) as u8, (i & 31) as u8]))
        .collect()];
    while boxes.len() < 255 {
        // split the box with the largest (range * population)
        let (bi, axis) = match boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() > 1)
            .map(|(i, b)| {
                let mut lo = [31u8; 3];
                let mut hi = [0u8; 3];
                let mut pop = 0u64;
                for (n, c) in b {
                    pop += *n as u64;
                    for k in 0..3 {
                        lo[k] = lo[k].min(c[k]);
                        hi[k] = hi[k].max(c[k]);
                    }
                }
                let ranges = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
                let axis = (0..3).max_by_key(|&k| ranges[k]).unwrap();
                (i, axis, ranges[axis] as u64 * (pop as f64).sqrt() as u64)
            })
            .max_by_key(|x| x.2)
        {
            Some((i, a, score)) if score > 0 => (i, a),
            _ => break,
        };
        let mut b = boxes.swap_remove(bi);
        b.sort_by_key(|(_, c)| c[axis]);
        let total: u64 = b.iter().map(|(n, _)| *n as u64).sum();
        let mut acc = 0u64;
        let mut cut = 1;
        for (k, (n, _)) in b.iter().enumerate() {
            acc += *n as u64;
            if acc * 2 >= total {
                cut = (k + 1).clamp(1, b.len() - 1);
                break;
            }
        }
        let rest = b.split_off(cut);
        boxes.push(b);
        boxes.push(rest);
    }
    boxes
        .iter()
        .map(|b| {
            let mut s = [0u64; 3];
            let mut n = 0u64;
            for (c, col) in b {
                for k in 0..3 {
                    s[k] += *c as u64 * (col[k] as u64 * 8 + 4);
                }
                n += *c as u64;
            }
            let n = n.max(1);
            [(s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8]
        })
        .collect()
}

struct Bits<'a> {
    out: &'a mut Vec<u8>,
    acc: u32,
    n: u32,
}

impl Bits<'_> {
    fn put(&mut self, code: u32, width: u32) {
        self.acc |= code << self.n;
        self.n += width;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    fn flush(&mut self) {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
    }
}

fn lzw(indices: &[u8]) -> Vec<u8> {
    const MIN: u32 = 8;
    let clear = 1u32 << MIN;
    let eoi = clear + 1;
    let mut data = Vec::new();
    let mut bits = Bits { out: &mut data, acc: 0, n: 0 };
    let mut dict: std::collections::HashMap<(u32, u8), u32> = std::collections::HashMap::new();
    let mut next = eoi + 1;
    let mut width = MIN + 1;
    bits.put(clear, width);
    let mut cur: Option<u32> = None;
    for &k in indices {
        match cur {
            None => cur = Some(k as u32),
            Some(c) => {
                if let Some(&code) = dict.get(&(c, k)) {
                    cur = Some(code);
                } else {
                    bits.put(c, width);
                    if next < 4096 {
                        dict.insert((c, k), next);
                        next += 1;
                        if next > (1 << width) && width < 12 {
                            width += 1;
                        }
                    } else {
                        bits.put(clear, width);
                        dict.clear();
                        next = eoi + 1;
                        width = MIN + 1;
                    }
                    cur = Some(k as u32);
                }
            }
        }
    }
    if let Some(c) = cur {
        bits.put(c, width);
    }
    bits.put(eoi, width);
    bits.flush();
    data
}

/// Write RGB frames (all `w x h`) as a looping GIF; `delay_cs` = frame delay in 1/100 s.
pub fn write(path: &Path, w: usize, h: usize, frames: &[Vec<u8>], delay_cs: u16) -> std::io::Result<()> {
    let pal = palette(frames);
    // nearest-colour lookup on the 5-bit grid
    let mut lut = vec![0u8; 32 * 32 * 32];
    for (i, l) in lut.iter_mut().enumerate() {
        let c = [((i >> 10) & 31) as i32 * 8 + 4, ((i >> 5) & 31) as i32 * 8 + 4, (i & 31) as i32 * 8 + 4];
        *l = pal
            .iter()
            .enumerate()
            .min_by_key(|(_, p)| {
                let d = [p[0] as i32 - c[0], p[1] as i32 - c[1], p[2] as i32 - c[2]];
                2 * d[0] * d[0] + 4 * d[1] * d[1] + 3 * d[2] * d[2]
            })
            .map(|(k, _)| k as u8)
            .unwrap_or(0);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.extend_from_slice(&[0xF7, 0, 0]); // global table, 256 entries
    for k in 0..256 {
        out.extend_from_slice(&pal.get(k).copied().unwrap_or([0, 0, 0]));
    }
    out.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    out.extend_from_slice(b"NETSCAPE2.0");
    out.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]); // loop forever
    const KEEP: u8 = 255; // transparent: pixel unchanged since the previous frame
    let mut prev: Vec<u8> = Vec::new();
    for (fi, f) in frames.iter().enumerate() {
        // disposal 1 (leave in place); transparency on for every frame after the first
        out.extend_from_slice(&[0x21, 0xF9, 0x04, if fi == 0 { 0x04 } else { 0x05 }]);
        out.extend_from_slice(&delay_cs.to_le_bytes());
        out.extend_from_slice(&[KEEP, 0x00]);
        out.push(0x2C);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&(w as u16).to_le_bytes());
        out.extend_from_slice(&(h as u16).to_le_bytes());
        out.push(0);
        out.push(8);
        let idx: Vec<u8> = f
            .chunks_exact(3)
            .map(|p| lut[((p[0] as usize >> 3) << 10) | ((p[1] as usize >> 3) << 5) | (p[2] as usize >> 3)])
            .collect();
        let enc: Vec<u8> = if prev.is_empty() {
            idx.clone()
        } else {
            idx.iter()
                .zip(prev.iter_mut())
                .map(|(&i, p)| {
                    // near-identical colours (grain, TAA shimmer) keep the old pixel: far smaller files
                    let (a, b) = (pal[i as usize], pal[*p as usize]);
                    let d = (0..3).map(|c| (a[c] as i32 - b[c] as i32).abs()).max().unwrap_or(0);
                    if d <= 6 {
                        KEEP
                    } else {
                        *p = i;
                        i
                    }
                })
                .collect()
        };
        if prev.is_empty() {
            prev = idx;
        }
        for block in lzw(&enc).chunks(255) {
            out.push(block.len() as u8);
            out.extend_from_slice(block);
        }
        out.push(0);
    }
    out.push(0x3B);
    std::fs::File::create(path)?.write_all(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference GIF LZW decoder (standard "early change"-free semantics, as browsers implement it).
    fn unlzw(data: &[u8]) -> Vec<u8> {
        let (clear, eoi) = (256usize, 257usize);
        let mut dict: Vec<Vec<u8>> = Vec::new();
        let reset = |d: &mut Vec<Vec<u8>>| {
            d.clear();
            d.extend((0..256).map(|i| vec![i as u8]));
            d.push(vec![]);
            d.push(vec![]);
        };
        reset(&mut dict);
        let (mut width, mut acc, mut n, mut pos) = (9u32, 0u32, 0u32, 0usize);
        let mut prev: Option<usize> = None;
        let mut out = Vec::new();
        loop {
            while n < width {
                acc |= (data[pos] as u32) << n;
                pos += 1;
                n += 8;
            }
            let code = (acc & ((1 << width) - 1)) as usize;
            acc >>= width;
            n -= width;
            if code == clear {
                reset(&mut dict);
                width = 9;
                prev = None;
                continue;
            }
            if code == eoi {
                return out;
            }
            let entry = if code < dict.len() {
                dict[code].clone()
            } else {
                let p = &dict[prev.unwrap()];
                let mut e = p.clone();
                e.push(p[0]);
                e
            };
            out.extend_from_slice(&entry);
            if let Some(p) = prev {
                if dict.len() < 4096 {
                    let mut e = dict[p].clone();
                    e.push(entry[0]);
                    dict.push(e);
                    if dict.len() == (1 << width) && width < 12 {
                        width += 1;
                    }
                }
            }
            prev = Some(code);
        }
    }

    #[test]
    fn lzw_roundtrips() {
        let mut s = 7u32;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s
        };
        for len in [0usize, 1, 2, 300, 5000, 60000] {
            // mix of runs and noise so the table both fills and resets
            let v: Vec<u8> =
                (0..len).map(|i| if (i / 97) % 2 == 0 { (rnd() % 7) as u8 } else { rnd() as u8 }).collect();
            assert_eq!(unlzw(&lzw(&v)), v, "len {len}");
        }
    }

    #[test]
    fn palette_is_bounded() {
        let f: Vec<u8> = (0..64 * 64 * 3).map(|i| (i * 37 % 251) as u8).collect();
        let p = palette(&[f]);
        assert!(!p.is_empty() && p.len() <= 255);
    }
}
