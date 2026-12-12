//! PNG writer (RGB8, adaptive row filters, real deflate) for snapshots and kitty frames, and a reader for textures
//! (every colour type, bit depths 1-16, all filters; not interlaced). No dependencies.

use std::io::Write;
use std::path::Path;

fn crc32(data: &[u8], mut crc: u32) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(data, crc32(kind, 0));
    out.extend_from_slice(&crc.to_be_bytes());
}

/// PNG bytes for an RGB8 image: each row gets the filter (none, sub, up, average, Paeth) with the smallest
/// sum of absolute residuals, then [`crate::deflate::zlib`] with hash chains of `chain` candidates.
pub fn encode(rgb: &[u8], w: usize, h: usize, chain: usize) -> Vec<u8> {
    let stride = w * 3;
    let mut raw = Vec::with_capacity((stride + 1) * h);
    let mut cand = vec![0u8; stride];
    let mut best = vec![0u8; stride];
    let zero = vec![0u8; stride];
    for y in 0..h {
        let row = &rgb[y * stride..(y + 1) * stride];
        let up = if y > 0 { &rgb[(y - 1) * stride..y * stride] } else { &zero[..] };
        let mut best_f = 0u8;
        let mut best_cost = u64::MAX;
        for f in 0..5u8 {
            let mut cost = 0u64;
            for i in 0..stride {
                let a = if i >= 3 { row[i - 3] } else { 0 };
                let c = if i >= 3 { up[i - 3] } else { 0 };
                let b = up[i];
                let p = match f {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((a as u16 + b as u16) / 2) as u8,
                    _ => paeth(a, b, c),
                };
                let r = row[i].wrapping_sub(p);
                cand[i] = r;
                cost += (r as i8).unsigned_abs() as u64;
            }
            if cost < best_cost {
                best_cost = cost;
                best_f = f;
                std::mem::swap(&mut best, &mut cand);
            }
        }
        raw.push(best_f);
        raw.extend_from_slice(&best);
    }
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &crate::deflate::zlib(&raw, chain));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

pub fn write_rgb(path: &Path, w: usize, h: usize, rgb: &[u8]) -> std::io::Result<()> {
    std::fs::File::create(path)?.write_all(&encode(rgb, w, h, 32))
}

/// An 8-bit RGBA image, rows top to bottom.
pub struct Rgba {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[u8; 4]>,
}

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(|| "png: truncated".to_string())
}

/// Decode a PNG file into RGBA8.
pub fn read(path: &Path) -> Result<Rgba, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    decode(&data).map_err(|e| format!("{}: {e}", path.display()))
}

/// Decode PNG bytes into RGBA8 (16-bit samples keep their high byte; tRNS alpha is applied).
pub fn decode(data: &[u8]) -> Result<Rgba, String> {
    if data.get(..8) != Some(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..]) {
        return Err("png: not a PNG file".into());
    }
    let (mut at, mut ihdr, mut plte, mut trns, mut idat) = (8usize, None, Vec::new(), Vec::new(), Vec::new());
    while at + 8 <= data.len() {
        let len = be32(data, at)? as usize;
        let kind = data.get(at + 4..at + 8).ok_or("png: truncated chunk")?;
        let body = data.get(at + 8..at + 8 + len).ok_or("png: chunk past end of file")?;
        match kind {
            b"IHDR" => ihdr = Some(body.to_vec()),
            b"PLTE" => plte = body.to_vec(),
            b"tRNS" => trns = body.to_vec(),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        at += 12 + len;
    }
    let ih = ihdr.ok_or("png: no IHDR")?;
    if ih.len() < 13 {
        return Err("png: short IHDR".into());
    }
    let (w, h) = (be32(&ih, 0)? as usize, be32(&ih, 4)? as usize);
    let (depth, ctype, interlace) = (ih[8] as usize, ih[9], ih[12]);
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| n > 1 << 24) {
        return Err(format!("png: unsupported size {w}x{h} (max 16 Mpx)"));
    }
    if interlace != 0 {
        return Err("png: interlaced images are not supported (re-save without interlacing)".into());
    }
    let chans = match ctype {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        c => return Err(format!("png: bad colour type {c}")),
    };
    let ok_depth = match ctype {
        0 => [1, 2, 4, 8, 16].contains(&depth),
        3 => [1, 2, 4, 8].contains(&depth),
        _ => [8, 16].contains(&depth),
    };
    if !ok_depth {
        return Err(format!("png: bad bit depth {depth} for colour type {ctype}"));
    }
    let bpp_bits = chans * depth;
    let stride = (w * bpp_bits).div_ceil(8);
    let bpp = bpp_bits.div_ceil(8); // filter step in bytes
    let raw = crate::inflate::zlib(&idat, (stride + 1) * h)?;
    if raw.len() < (stride + 1) * h {
        return Err("png: image data too short".into());
    }
    // unfilter in place into `img` (row-major, `stride` bytes per row)
    let mut img = vec![0u8; stride * h];
    for y in 0..h {
        let ft = raw[y * (stride + 1)];
        let src = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let (done, cur) = img.split_at_mut(y * stride);
        let cur = &mut cur[..stride];
        let up = if y > 0 { &done[(y - 1) * stride..] } else { &[][..] };
        for x in 0..stride {
            let a = if x >= bpp { cur[x - bpp] as i32 } else { 0 };
            let b = up.get(x).copied().unwrap_or(0) as i32;
            let c = if x >= bpp { up.get(x - bpp).copied().unwrap_or(0) as i32 } else { 0 };
            let pred = match ft {
                0 => 0,
                1 => a,
                2 => b,
                3 => (a + b) / 2,
                4 => {
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        b
                    } else {
                        c
                    }
                }
                f => return Err(format!("png: bad filter type {f}")),
            };
            cur[x] = (src[x] as i32 + pred) as u8;
        }
    }
    // sample k (0-based, in channel units) of row y, scaled to 8 bits
    let max = (1u32 << depth.min(8)) - 1;
    let sample = |y: usize, k: usize| -> u8 {
        let row = &img[y * stride..(y + 1) * stride];
        match depth {
            16 => row[k * 2],
            8 => row[k],
            d => {
                let bit = k * d;
                let v = (row[bit / 8] >> (8 - d - bit % 8)) as u32 & max;
                (v * 255 / max) as u8
            }
        }
    };
    // sample k at full precision (palette indices, tRNS colour keys)
    let raw = |y: usize, k: usize| -> u32 {
        let row = &img[y * stride..(y + 1) * stride];
        match depth {
            16 => (row[k * 2] as u32) << 8 | row[k * 2 + 1] as u32,
            8 => row[k] as u32,
            d => {
                let bit = k * d;
                (row[bit / 8] >> (8 - d - bit % 8)) as u32 & max
            }
        }
    };
    // tRNS for grey / RGB is one colour key (16-bit fields) that becomes fully transparent
    let key = |i: usize| trns.get(i * 2..i * 2 + 2).map(|b| (b[0] as u32) << 8 | b[1] as u32);
    let (key_g, key_rgb) = (key(0), (key(0), key(1), key(2)));
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            px.push(match ctype {
                0 => {
                    let g = sample(y, x);
                    [g, g, g, if key_g == Some(raw(y, x)) { 0 } else { 255 }]
                }
                2 => {
                    let hit = matches!(key_rgb, (Some(r), Some(g), Some(b))
                        if (r, g, b) == (raw(y, x * 3), raw(y, x * 3 + 1), raw(y, x * 3 + 2)));
                    [sample(y, x * 3), sample(y, x * 3 + 1), sample(y, x * 3 + 2), if hit { 0 } else { 255 }]
                }
                3 => {
                    let i = raw(y, x) as usize;
                    let c = plte.get(i * 3..i * 3 + 3).ok_or("png: palette index out of range")?;
                    [c[0], c[1], c[2], trns.get(i).copied().unwrap_or(255)]
                }
                4 => {
                    let g = sample(y, x * 2);
                    [g, g, g, sample(y, x * 2 + 1)]
                }
                _ => [sample(y, x * 4), sample(y, x * 4 + 1), sample(y, x * 4 + 2), sample(y, x * 4 + 3)],
            });
        }
    }
    Ok(Rgba { w, h, px })
}
