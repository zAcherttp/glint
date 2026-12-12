//! JPEG decoder (baseline SOF0/SOF1 and progressive SOF2, Huffman, 8-bit): greyscale, YCbCr or Adobe RGB,
//! any chroma subsampling, interleaved and single-component scans, spectral selection and successive
//! approximation, restart markers. Lossless and arithmetic-coded files are refused with an error. Used for
//! glTF textures and the `image` pattern. Dependency-free.

use crate::png::Rgba;

const ZZ: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54,
    47, 55, 62, 63,
];

#[derive(Clone, Default)]
struct Huff {
    maxcode: [i32; 17],
    mincode: [i32; 17],
    valptr: [i32; 17],
    vals: Vec<u8>,
}

impl Huff {
    fn new(counts: &[u8; 16], vals: Vec<u8>) -> Result<Huff, String> {
        let mut h = Huff { vals, ..Huff::default() };
        let (mut code, mut k) = (0i32, 0i32);
        for l in 1..=16 {
            let n = counts[l - 1] as i32;
            h.valptr[l] = k;
            h.mincode[l] = code;
            code += n;
            k += n;
            h.maxcode[l] = if n > 0 { code - 1 } else { -1 };
            if code > 1 << l {
                return Err("jpeg: bad Huffman table".into());
            }
            code <<= 1;
        }
        if k as usize > h.vals.len() {
            return Err("jpeg: short Huffman table".into());
        }
        Ok(h)
    }
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u32,
}

impl Bits<'_> {
    fn fill(&mut self) {
        while self.cnt <= 24 {
            let mut b = 0u8;
            if self.pos < self.d.len() {
                b = self.d[self.pos];
                if b == 0xFF {
                    match self.d.get(self.pos + 1) {
                        Some(0x00) => self.pos += 2, // stuffed zero byte
                        _ => b = 0,                  // a marker: feed zeros, do not consume it
                    }
                } else {
                    self.pos += 1;
                }
            }
            self.buf |= (b as u32) << (24 - self.cnt);
            self.cnt += 8;
        }
    }
    fn bit(&mut self) -> u32 {
        if self.cnt == 0 {
            self.fill();
        }
        let v = self.buf >> 31;
        self.buf <<= 1;
        self.cnt -= 1;
        v
    }
    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.cnt < n {
            self.fill();
        }
        let v = self.buf >> (32 - n);
        self.buf <<= n;
        self.cnt -= n;
        v
    }
    fn decode(&mut self, h: &Huff) -> Result<u8, String> {
        let mut code = self.bit() as i32;
        for l in 1..=16 {
            if code <= h.maxcode[l] {
                let i = (h.valptr[l] + code - h.mincode[l]) as usize;
                return h.vals.get(i).copied().ok_or_else(|| "jpeg: bad Huffman code".to_string());
            }
            code = (code << 1) | self.bit() as i32;
        }
        Err("jpeg: bad Huffman code".into())
    }
    /// Value of category `s` (JPEG "receive + extend").
    fn receive(&mut self, s: u32) -> i32 {
        if s == 0 {
            return 0;
        }
        let v = self.bits(s.min(16)) as i32;
        if v < 1 << (s - 1) {
            v - (1 << s) + 1
        } else {
            v
        }
    }
    /// Drop buffered bits and step over an RSTn marker. Any other marker ends the search without being
    /// consumed (a missing RSTn must not swallow the next scan header); the bit reader then feeds zeros.
    fn restart(&mut self) {
        self.buf = 0;
        self.cnt = 0;
        while self.pos + 1 < self.d.len() {
            if self.d[self.pos] == 0xFF {
                match self.d[self.pos + 1] {
                    0xD0..=0xD7 => {
                        self.pos += 2;
                        return;
                    }
                    0x00 | 0xFF => {}
                    _ => return,
                }
            }
            self.pos += 1;
        }
    }
}

struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// plane of decoded samples, `bw * 8` wide (padded to whole MCUs)
    plane: Vec<u8>,
    bw: usize,
    bh: usize,
    dc_pred: i32,
    td: usize,
    ta: usize,
    decoded: bool,
    /// progressive only: quantised coefficients, 64 per block in natural order, `bw * bh` blocks
    coefs: Vec<i32>,
    /// progressive only: the quantisation table as it was at this component's first scan
    q: Option<[u16; 64]>,
}

fn idct_table() -> [[f32; 8]; 8] {
    let mut c = [[0.0f32; 8]; 8];
    for (x, row) in c.iter_mut().enumerate() {
        for (u, v) in row.iter_mut().enumerate() {
            let cu = if u == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
            *v = cu * ((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI / 16.0).cos() * 0.5;
        }
    }
    c
}

fn idct(coef: &[f32; 64], t: &[[f32; 8]; 8], out: &mut [u8], stride: usize) {
    let mut tmp = [0.0f32; 64];
    // rows: tmp[v][x] = sum_u coef[v][u] t[x][u]
    for v in 0..8 {
        for x in 0..8 {
            let mut s = 0.0;
            for u in 0..8 {
                s += coef[v * 8 + u] * t[x][u];
            }
            tmp[v * 8 + x] = s;
        }
    }
    for x in 0..8 {
        for y in 0..8 {
            let mut s = 0.0;
            for v in 0..8 {
                s += tmp[v * 8 + x] * t[y][v];
            }
            out[y * stride + x] = (s + 128.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn be16(d: &[u8], at: usize) -> Result<usize, String> {
    d.get(at..at + 2).map(|b| (b[0] as usize) << 8 | b[1] as usize).ok_or_else(|| "jpeg: truncated".to_string())
}

/// Is this a JPEG file (SOI marker)?
pub fn is_jpeg(d: &[u8]) -> bool {
    d.starts_with(&[0xFF, 0xD8])
}

/// Decode a baseline JPEG into RGBA8.
pub fn decode(d: &[u8]) -> Result<Rgba, String> {
    if !is_jpeg(d) {
        return Err("jpeg: not a JPEG file".into());
    }
    let mut qt = [[0u16; 64]; 4];
    let mut dc: [Huff; 4] = Default::default();
    let mut ac: [Huff; 4] = Default::default();
    let (mut w, mut h) = (0usize, 0usize);
    let mut comps: Vec<Comp> = Vec::new();
    let (mut hmax, mut vmax) = (1usize, 1usize);
    let mut restart = 0usize;
    let mut adobe: Option<u8> = None;
    let mut prog = false;
    let t = idct_table();
    let mut at = 2;
    loop {
        // find the next marker
        while at < d.len() && d[at] != 0xFF {
            at += 1;
        }
        while at < d.len() && d[at] == 0xFF {
            at += 1;
        }
        let m = d.get(at).copied();
        at += 1;
        // a progressive image is complete at EOI; a truncated one shows what its scans so far refined
        let rgb = |comps: &[Comp]| {
            let ids: Vec<u8> = comps.iter().map(|c| c.id).collect();
            comps.len() == 3 && (adobe == Some(0) || (adobe.is_none() && ids == b"RGB"))
        };
        if prog && matches!(m, None | Some(0xD9)) && comps.iter().any(|c| c.decoded) {
            for c in comps.iter_mut() {
                finish_coefs(c, &qt, &t);
            }
            return Ok(assemble(&comps, w, h, hmax, vmax, rgb(&comps)));
        }
        let Some(m) = m else { return Err("jpeg: no image data".into()) };
        match m {
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            0xD9 => return Err("jpeg: no scan before end of image".into()),
            _ => {}
        }
        let len = be16(d, at)?;
        let seg = d.get(at + 2..at + len).ok_or("jpeg: segment past end of file")?;
        match m {
            0xDB => {
                let mut i = 0;
                while i < seg.len() {
                    let (pq, tq) = ((seg[i] >> 4) as usize, (seg[i] & 15) as usize);
                    i += 1;
                    let q = qt.get_mut(tq).ok_or("jpeg: bad quant table id")?;
                    for (k, v) in q.iter_mut().enumerate() {
                        *v = if pq == 0 {
                            *seg.get(i + k).ok_or("jpeg: short DQT")? as u16
                        } else {
                            be16(seg, i + k * 2)? as u16
                        };
                    }
                    i += if pq == 0 { 64 } else { 128 };
                }
            }
            0xC4 => {
                let mut i = 0;
                while i + 17 <= seg.len() {
                    let (tc, th) = (seg[i] >> 4, (seg[i] & 15) as usize);
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[i + 1..i + 17]);
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let vals = seg.get(i + 17..i + 17 + n).ok_or("jpeg: short DHT")?.to_vec();
                    let tab = Huff::new(&counts, vals)?;
                    match (tc, th) {
                        (0, 0..=3) => dc[th] = tab,
                        (1, 0..=3) => ac[th] = tab,
                        _ => return Err("jpeg: bad Huffman table id".into()),
                    }
                    i += 17 + n;
                }
            }
            0xC0..=0xC2 => {
                if !comps.is_empty() {
                    return Err("jpeg: second frame header".into());
                }
                prog = m == 0xC2;
                if seg.len() < 6 || seg[0] != 8 {
                    return Err("jpeg: only 8-bit samples are supported".into());
                }
                h = be16(seg, 1)?;
                w = be16(seg, 3)?;
                let n = seg[5] as usize;
                if w == 0 || h == 0 || w * h > 1 << 24 {
                    return Err(format!("jpeg: unsupported size {w}x{h}"));
                }
                if n != 1 && n != 3 {
                    return Err(format!("jpeg: {n} components (only greyscale and YCbCr are supported)"));
                }
                for c in 0..n {
                    let b = seg.get(6 + c * 3..9 + c * 3).ok_or("jpeg: short SOF")?;
                    let (hs, vs) = ((b[1] >> 4) as usize, (b[1] & 15) as usize);
                    if !(1..=4).contains(&hs) || !(1..=4).contains(&vs) || b[2] > 3 {
                        return Err("jpeg: bad component sampling".into());
                    }
                    comps.push(Comp {
                        id: b[0],
                        h: hs,
                        v: vs,
                        tq: b[2] as usize,
                        plane: Vec::new(),
                        bw: 0,
                        bh: 0,
                        dc_pred: 0,
                        td: 0,
                        ta: 0,
                        decoded: false,
                        coefs: Vec::new(),
                        q: None,
                    });
                }
                hmax = comps.iter().map(|c| c.h).max().unwrap_or(1);
                vmax = comps.iter().map(|c| c.v).max().unwrap_or(1);
                let (mx, my) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
                for c in comps.iter_mut() {
                    c.bw = mx * c.h;
                    c.bh = my * c.v;
                    c.plane = vec![0; c.bw * 8 * c.bh * 8];
                    if prog {
                        c.coefs = vec![0; c.bw * c.bh * 64];
                    }
                }
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err("jpeg: lossless or arithmetic-coded JPEG is not supported".into());
            }
            0xDD => restart = be16(seg, 0)?,
            // Adobe APP14: transform 0 means the three components are RGB, not YCbCr
            0xEE if seg.starts_with(b"Adobe") && seg.len() >= 12 => adobe = Some(seg[11]),
            0xDA => {
                if comps.is_empty() {
                    return Err("jpeg: scan before frame header".into());
                }
                let ns = *seg.first().ok_or("jpeg: short SOS")? as usize;
                let mut sc = Vec::new();
                for k in 0..ns {
                    let b = seg.get(1 + k * 2..3 + k * 2).ok_or("jpeg: short SOS")?;
                    let ci = comps.iter().position(|c| c.id == b[0]).ok_or("jpeg: scan names unknown component")?;
                    comps[ci].td = (b[1] >> 4) as usize & 3;
                    comps[ci].ta = (b[1] & 15) as usize & 3;
                    sc.push(ci);
                }
                at += len;
                if prog {
                    let p = seg.get(1 + ns * 2..4 + ns * 2).ok_or("jpeg: short SOS")?;
                    let spec =
                        Spec { ss: p[0] as usize, se: p[1] as usize, ah: (p[2] >> 4) as u32, al: (p[2] & 15) as u32 };
                    if spec.ss > spec.se || spec.se > 63 || spec.al > 13 || (spec.ss == 0 && spec.se != 0) {
                        return Err("jpeg: bad progressive scan parameters".into());
                    }
                    if spec.ss > 0 && sc.len() != 1 {
                        return Err("jpeg: interleaved AC scan".into());
                    }
                    for &ci in &sc {
                        let tq = comps[ci].tq;
                        comps[ci].q.get_or_insert(qt[tq]);
                    }
                    at = scan_prog(d, at, &mut comps, &sc, &dc, &ac, restart, w, h, hmax, vmax, spec)?;
                } else {
                    at = scan(d, at, &mut comps, &sc, &qt, &dc, &ac, restart, w, h, hmax, vmax, &t)?;
                }
                for &ci in &sc {
                    comps[ci].decoded = true;
                }
                if !prog && comps.iter().all(|c| c.decoded) {
                    // RGB when Adobe says so, or (no Adobe marker) when the component ids spell R, G, B
                    return Ok(assemble(&comps, w, h, hmax, vmax, rgb(&comps)));
                }
                continue;
            }
            _ => {}
        }
        at += len;
    }
}

#[allow(clippy::too_many_arguments)]
fn scan(
    d: &[u8],
    start: usize,
    comps: &mut [Comp],
    sc: &[usize],
    qt: &[[u16; 64]; 4],
    dc: &[Huff; 4],
    ac: &[Huff; 4],
    restart: usize,
    w: usize,
    h: usize,
    hmax: usize,
    vmax: usize,
    t: &[[f32; 8]; 8],
) -> Result<usize, String> {
    let mut b = Bits { d, pos: start, buf: 0, cnt: 0 };
    for &ci in sc {
        comps[ci].dc_pred = 0;
    }
    // interleaved: whole MCUs; one component: its own blocks (only those covering the image)
    let (units_x, units_y) = if sc.len() == 1 {
        let c = &comps[sc[0]];
        ((w * c.h).div_ceil(hmax).div_ceil(8), (h * c.v).div_ceil(vmax).div_ceil(8))
    } else {
        (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax))
    };
    let mut coef = [0.0f32; 64];
    let mut n = 0usize;
    for uy in 0..units_y {
        for ux in 0..units_x {
            if restart > 0 && n > 0 && n % restart == 0 {
                b.restart();
                for &ci in sc {
                    comps[ci].dc_pred = 0;
                }
            }
            n += 1;
            for &ci in sc {
                let (bh_, bv_) = if sc.len() == 1 { (1, 1) } else { (comps[ci].h, comps[ci].v) };
                for by in 0..bv_ {
                    for bx in 0..bh_ {
                        let c = &mut comps[ci];
                        let q = &qt[c.tq];
                        coef.fill(0.0);
                        let s = b.decode(&dc[c.td])? as u32;
                        if s > 11 {
                            return Err("jpeg: bad DC category".into());
                        }
                        // clamped: hostile input must not overflow the running sum
                        c.dc_pred = (c.dc_pred + b.receive(s)).clamp(-(1 << 20), 1 << 20);
                        coef[0] = c.dc_pred as f32 * q[0] as f32;
                        let mut k = 1;
                        while k < 64 {
                            let rs = b.decode(&ac[c.ta])?;
                            let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
                            if s == 0 {
                                if r == 15 {
                                    k += 16;
                                    continue;
                                }
                                break; // end of block
                            }
                            k += r;
                            if k > 63 {
                                return Err("jpeg: AC coefficients overrun the block".into());
                            }
                            coef[ZZ[k]] = b.receive(s) as f32 * q[k] as f32;
                            k += 1;
                        }
                        let (blx, bly) = if sc.len() == 1 { (ux, uy) } else { (ux * c.h + bx, uy * c.v + by) };
                        if blx < c.bw && bly < c.bh {
                            let stride = c.bw * 8;
                            idct(&coef, t, &mut c.plane[bly * 8 * stride + blx * 8..], stride);
                        }
                    }
                }
            }
        }
    }
    // continue after the entropy-coded data: the next marker that is not a stuffed byte or RSTn
    let mut p = b.pos;
    while p + 1 < d.len() && !(d[p] == 0xFF && d[p + 1] != 0 && !(0xD0..=0xD7).contains(&d[p + 1])) {
        p += 1;
    }
    Ok(p)
}

/// Progressive scan header: spectral band `ss..=se` (zigzag), successive-approximation bits `ah` / `al`.
#[derive(Clone, Copy)]
struct Spec {
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
}

/// One progressive scan into the components' coefficient buffers (ITU T.81 G.1.2; the refinement logic
/// follows libjpeg's `decode_mcu_AC_refine`).
#[allow(clippy::too_many_arguments)]
fn scan_prog(
    d: &[u8],
    start: usize,
    comps: &mut [Comp],
    sc: &[usize],
    dc: &[Huff; 4],
    ac: &[Huff; 4],
    restart: usize,
    w: usize,
    h: usize,
    hmax: usize,
    vmax: usize,
    sp: Spec,
) -> Result<usize, String> {
    let mut b = Bits { d, pos: start, buf: 0, cnt: 0 };
    for &ci in sc {
        comps[ci].dc_pred = 0;
    }
    let single = sc.len() == 1;
    let (units_x, units_y) = if single {
        let c = &comps[sc[0]];
        ((w * c.h).div_ceil(hmax).div_ceil(8), (h * c.v).div_ceil(vmax).div_ceil(8))
    } else {
        (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax))
    };
    let (p1, m1) = (1i32 << sp.al, -1i32 << sp.al);
    let mut eobrun = 0u32;
    let mut n = 0usize;
    for uy in 0..units_y {
        for ux in 0..units_x {
            if restart > 0 && n > 0 && n % restart == 0 {
                b.restart();
                eobrun = 0;
                for &ci in sc {
                    comps[ci].dc_pred = 0;
                }
            }
            n += 1;
            for &ci in sc {
                let (bh_, bv_) = if single { (1, 1) } else { (comps[ci].h, comps[ci].v) };
                for by in 0..bv_ {
                    for bx in 0..bh_ {
                        let c = &mut comps[ci];
                        let (blx, bly) = if single { (ux, uy) } else { (ux * c.h + bx, uy * c.v + by) };
                        let mut scratch = [0i32; 64];
                        let blk: &mut [i32] = if blx < c.bw && bly < c.bh {
                            let o = (bly * c.bw + blx) * 64;
                            &mut c.coefs[o..o + 64]
                        } else {
                            &mut scratch
                        };
                        if sp.ss == 0 {
                            if sp.ah == 0 {
                                let s = b.decode(&dc[c.td])? as u32;
                                if s > 11 {
                                    return Err("jpeg: bad DC category".into());
                                }
                                c.dc_pred = (c.dc_pred + b.receive(s)).clamp(-(1 << 16), 1 << 16);
                                blk[0] = c.dc_pred << sp.al;
                            } else if b.bit() == 1 {
                                blk[0] |= p1;
                            }
                        } else if sp.ah == 0 {
                            if eobrun > 0 {
                                eobrun -= 1;
                                continue;
                            }
                            let mut k = sp.ss;
                            while k <= sp.se {
                                let rs = b.decode(&ac[c.ta])?;
                                let (r, s) = ((rs >> 4) as u32, (rs & 15) as u32);
                                if s == 0 {
                                    if r < 15 {
                                        eobrun = (1 << r) - 1 + b.bits(r);
                                        break;
                                    }
                                    k += 16;
                                    continue;
                                }
                                k += r as usize;
                                if k > sp.se {
                                    return Err("jpeg: AC coefficients overrun the band".into());
                                }
                                blk[ZZ[k]] = b.receive(s) * p1;
                                k += 1;
                            }
                        } else {
                            let mut k = sp.ss;
                            let refine = |blk: &mut [i32], z: usize, b: &mut Bits| {
                                if b.bit() == 1 && blk[z] & p1 == 0 {
                                    blk[z] += if blk[z] >= 0 { p1 } else { m1 };
                                }
                            };
                            if eobrun == 0 {
                                while k <= sp.se {
                                    let rs = b.decode(&ac[c.ta])?;
                                    let (mut r, s) = ((rs >> 4) as i32, (rs & 15) as u32);
                                    let mut val = 0;
                                    if s != 0 {
                                        if s != 1 {
                                            return Err("jpeg: bad refinement code".into());
                                        }
                                        val = if b.bit() == 1 { p1 } else { m1 };
                                    } else if r != 15 {
                                        eobrun = (1 << r) + b.bits(r as u32);
                                        break;
                                    }
                                    while k <= sp.se {
                                        let z = ZZ[k];
                                        if blk[z] != 0 {
                                            refine(blk, z, &mut b);
                                        } else {
                                            r -= 1;
                                            if r < 0 {
                                                break;
                                            }
                                        }
                                        k += 1;
                                    }
                                    if val != 0 {
                                        if k > sp.se {
                                            return Err("jpeg: refinement overruns the band".into());
                                        }
                                        blk[ZZ[k]] = val;
                                    }
                                    k += 1;
                                }
                            }
                            if eobrun > 0 {
                                while k <= sp.se {
                                    if blk[ZZ[k]] != 0 {
                                        refine(blk, ZZ[k], &mut b);
                                    }
                                    k += 1;
                                }
                                eobrun -= 1;
                            }
                        }
                    }
                }
            }
        }
    }
    let mut p = b.pos;
    while p + 1 < d.len() && !(d[p] == 0xFF && d[p + 1] != 0 && !(0xD0..=0xD7).contains(&d[p + 1])) {
        p += 1;
    }
    Ok(p)
}

/// Dequantise and inverse-transform a progressive component's coefficients into its sample plane.
fn finish_coefs(c: &mut Comp, qt: &[[u16; 64]; 4], t: &[[f32; 8]; 8]) {
    let q = c.q.unwrap_or(qt[c.tq]);
    let stride = c.bw * 8;
    let mut coef = [0.0f32; 64];
    for bly in 0..c.bh {
        for blx in 0..c.bw {
            let o = (bly * c.bw + blx) * 64;
            for (k, &z) in ZZ.iter().enumerate() {
                coef[z] = c.coefs[o + z] as f32 * q[k] as f32;
            }
            idct(&coef, t, &mut c.plane[bly * 8 * stride + blx * 8..], stride);
        }
    }
}

fn assemble(comps: &[Comp], w: usize, h: usize, hmax: usize, vmax: usize, rgb: bool) -> Rgba {
    // centred bilinear upsampling of subsampled planes: the same weights as libjpeg's "fancy" upsampling
    let at = |c: &Comp, x: usize, y: usize| -> f32 {
        let stride = c.bw * 8;
        if c.h == hmax && c.v == vmax {
            return c.plane[y * stride + x] as f32;
        }
        let (cw, ch) = ((w * c.h).div_ceil(hmax), (h * c.v).div_ceil(vmax));
        let fx = ((x as f32 + 0.5) * c.h as f32 / hmax as f32 - 0.5).clamp(0.0, (cw - 1) as f32);
        let fy = ((y as f32 + 0.5) * c.v as f32 / vmax as f32 - 0.5).clamp(0.0, (ch - 1) as f32);
        let (x0, y0) = (fx as usize, fy as usize);
        let (x1, y1) = ((x0 + 1).min(cw - 1), (y0 + 1).min(ch - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let p = |x: usize, y: usize| c.plane[y * stride + x] as f32;
        let top = p(x0, y0) + (p(x1, y0) - p(x0, y0)) * tx;
        let bot = p(x0, y1) + (p(x1, y1) - p(x0, y1)) * tx;
        top + (bot - top) * ty
    };
    let mut px = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            if comps.len() == 1 {
                let g = at(&comps[0], x, y) as u8;
                px.push([g, g, g, 255]);
            } else if rgb {
                let f = |v: f32| v.round().clamp(0.0, 255.0) as u8;
                px.push([f(at(&comps[0], x, y)), f(at(&comps[1], x, y)), f(at(&comps[2], x, y)), 255]);
            } else {
                let (yy, cb, cr) = (at(&comps[0], x, y), at(&comps[1], x, y) - 128.0, at(&comps[2], x, y) - 128.0);
                let f = |v: f32| v.round().clamp(0.0, 255.0) as u8;
                px.push([f(yy + 1.402 * cr), f(yy - 0.344_136 * cb - 0.714_136 * cr), f(yy + 1.772 * cb), 255]);
            }
        }
    }
    Rgba { w, h, px }
}
