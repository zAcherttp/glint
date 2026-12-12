//! DEFLATE / zlib decoder (RFC 1950/1951): stored, fixed and dynamic Huffman blocks. Dependency-free,
//! small rather than fast: it only decodes texture files at load time. Output is capped so a hostile
//! file cannot exhaust memory.

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    cnt: u32,
}

impl Bits<'_> {
    fn bits(&mut self, n: u32) -> Result<u32, String> {
        while self.cnt < n {
            let b = *self.data.get(self.pos).ok_or("inflate: unexpected end of data")?;
            self.pos += 1;
            self.buf |= (b as u32) << self.cnt;
            self.cnt += 8;
        }
        let v = self.buf & ((1u32 << n) - 1);
        self.buf >>= n;
        self.cnt -= n;
        Ok(v)
    }
}

/// Canonical Huffman table: code count per length and the symbols in code order.
struct Huff {
    count: [u16; 16],
    sym: Vec<u16>,
}

impl Huff {
    fn new(lengths: &[u8]) -> Result<Huff, String> {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        // reject over-subscribed codes (incomplete ones are legal, e.g. a single distance code)
        let mut left = 1i32;
        for &c in &count[1..] {
            left = left * 2 - c as i32;
            if left < 0 {
                return Err("inflate: bad Huffman code lengths".into());
            }
        }
        let mut offs = [0u16; 16];
        for l in 1..15 {
            offs[l + 1] = offs[l] + count[l];
        }
        let mut sym = vec![0u16; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                sym[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Ok(Huff { count, sym })
    }

    fn decode(&self, b: &mut Bits) -> Result<u16, String> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.bits(1)? as i32;
            let c = self.count[len] as i32;
            if code - first < c {
                return Ok(self.sym[(index + code - first) as usize]);
            }
            index += c;
            first = (first + c) << 1;
            code <<= 1;
        }
        Err("inflate: bad Huffman code".into())
    }
}

const LBASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DEXT: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

fn codes(b: &mut Bits, out: &mut Vec<u8>, lit: &Huff, dist: &Huff, max: usize) -> Result<(), String> {
    loop {
        let s = lit.decode(b)? as usize;
        if s < 256 {
            if out.len() >= max {
                return Err("inflate: output larger than expected".into());
            }
            out.push(s as u8);
        } else if s == 256 {
            return Ok(());
        } else {
            let s = s - 257;
            if s >= 29 {
                return Err("inflate: bad length symbol".into());
            }
            let len = LBASE[s] as usize + b.bits(LEXT[s] as u32)? as usize;
            let d = dist.decode(b)? as usize;
            if d >= 30 {
                return Err("inflate: bad distance symbol".into());
            }
            let back = DBASE[d] as usize + b.bits(DEXT[d] as u32)? as usize;
            if back > out.len() {
                return Err("inflate: distance before start of output".into());
            }
            if out.len() + len > max {
                return Err("inflate: output larger than expected".into());
            }
            let start = out.len() - back;
            for k in 0..len {
                out.push(out[start + k]); // byte by byte: copies may overlap themselves
            }
        }
    }
}

/// Decode a raw DEFLATE stream, producing at most `max` bytes.
pub fn inflate(data: &[u8], max: usize) -> Result<Vec<u8>, String> {
    let mut b = Bits { data, pos: 0, buf: 0, cnt: 0 };
    let mut out = Vec::new();
    loop {
        let last = b.bits(1)?;
        match b.bits(2)? {
            0 => {
                // stored: skip to a byte boundary, then LEN, NLEN and raw bytes
                b.buf = 0;
                b.cnt = 0;
                let hdr = data.get(b.pos..b.pos + 4).ok_or("inflate: truncated stored block")?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                if len != !u16::from_le_bytes([hdr[2], hdr[3]]) as usize {
                    return Err("inflate: stored block length check failed".into());
                }
                b.pos += 4;
                let raw = data.get(b.pos..b.pos + len).ok_or("inflate: truncated stored block")?;
                if out.len() + len > max {
                    return Err("inflate: output larger than expected".into());
                }
                out.extend_from_slice(raw);
                b.pos += len;
            }
            1 => {
                let mut l = [0u8; 288];
                l[..144].fill(8);
                l[144..256].fill(9);
                l[256..280].fill(7);
                l[280..].fill(8);
                let (lit, dist) = (Huff::new(&l)?, Huff::new(&[5u8; 30])?);
                codes(&mut b, &mut out, &lit, &dist, max)?;
            }
            2 => {
                let hlit = b.bits(5)? as usize + 257;
                let hdist = b.bits(5)? as usize + 1;
                let hclen = b.bits(4)? as usize + 4;
                if hlit > 286 || hdist > 30 {
                    return Err("inflate: bad dynamic block header".into());
                }
                const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
                let mut cl = [0u8; 19];
                for &i in &ORDER[..hclen] {
                    cl[i] = b.bits(3)? as u8;
                }
                let clh = Huff::new(&cl)?;
                let mut lens = vec![0u8; hlit + hdist];
                let mut i = 0;
                while i < lens.len() {
                    let s = clh.decode(&mut b)?;
                    let (val, rep) = match s {
                        0..=15 => (s as u8, 1),
                        16 => {
                            let prev = *lens.get(i.wrapping_sub(1)).ok_or("inflate: repeat with no previous length")?;
                            (prev, 3 + b.bits(2)? as usize)
                        }
                        17 => (0, 3 + b.bits(3)? as usize),
                        _ => (0, 11 + b.bits(7)? as usize),
                    };
                    if i + rep > lens.len() {
                        return Err("inflate: code lengths overrun".into());
                    }
                    lens[i..i + rep].fill(val);
                    i += rep;
                }
                if lens[256] == 0 {
                    return Err("inflate: no end-of-block code".into());
                }
                let (lit, dist) = (Huff::new(&lens[..hlit])?, Huff::new(&lens[hlit..])?);
                codes(&mut b, &mut out, &lit, &dist, max)?;
            }
            _ => return Err("inflate: bad block type".into()),
        }
        if last == 1 {
            return Ok(out);
        }
    }
}

/// Decode a zlib stream (2-byte header, DEFLATE data; the Adler-32 trailer is not checked).
pub fn zlib(data: &[u8], max: usize) -> Result<Vec<u8>, String> {
    let h = data.get(..2).ok_or("zlib: truncated header")?;
    if h[0] & 0x0f != 8 || ((h[0] as u16) << 8 | h[1] as u16) % 31 != 0 || h[1] & 0x20 != 0 {
        return Err("zlib: bad header".into());
    }
    inflate(&data[2..], max)
}
