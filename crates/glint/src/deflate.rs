//! DEFLATE / zlib encoder (RFC 1950/1951): hash-chain LZ77 and one dynamic Huffman block per 64K symbols,
//! with length-limited canonical codes. Dependency-free; fast enough to compress every kitty frame (a few
//! milliseconds for a 480x280 PNG). `chain` trades speed for size: 4 is quick, 64 is thorough.

const WIN: usize = 32768;
const HBITS: u32 = 15;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const BLOCK: usize = 1 << 16;

const LBASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DEXT: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
/// Order the code-length code lengths are sent in.
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

struct BitOut {
    buf: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitOut {
    #[inline]
    fn put(&mut self, v: u32, n: u32) {
        self.acc |= (v as u64) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.buf.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    fn flush(&mut self) {
        if self.n > 0 {
            self.buf.push(self.acc as u8);
        }
        self.acc = 0;
        self.n = 0;
    }
}

/// A token: a literal byte (< 256) or a match, `MATCH | len << 15 | (dist - 1)`.
const MATCH: u32 = 1 << 31;

#[inline]
fn hash3(d: &[u8], i: usize) -> usize {
    let v = d[i] as u32 | (d[i + 1] as u32) << 8 | (d[i + 2] as u32) << 16;
    (v.wrapping_mul(0x9E37_79B1) >> (32 - HBITS)) as usize
}

/// Greedy LZ77 over hash chains of three-byte prefixes, at most `chain` candidates per position.
fn lz77(d: &[u8], chain: usize) -> Vec<u32> {
    let n = d.len();
    let mut toks = Vec::with_capacity(n / 2 + 16);
    let mut head = vec![u32::MAX; 1 << HBITS];
    let mut prev = vec![u32::MAX; WIN];
    let insert = |head: &mut [u32], prev: &mut [u32], i: usize| {
        let h = hash3(d, i);
        prev[i & (WIN - 1)] = head[h];
        head[h] = i as u32;
    };
    let mut i = 0;
    while i < n {
        let (mut best, mut bdist) = (0usize, 0usize);
        if i + MIN_MATCH <= n {
            let lim = (n - i).min(MAX_MATCH);
            let mut c = head[hash3(d, i)];
            let mut left = chain;
            while c != u32::MAX && left > 0 {
                let cu = c as usize;
                if cu >= i || i - cu > WIN {
                    break;
                }
                // check the byte that would beat the current best first: most candidates fail there
                if d[cu + best.min(lim - 1)] == d[i + best.min(lim - 1)] {
                    let mut l = 0;
                    while l < lim && d[cu + l] == d[i + l] {
                        l += 1;
                    }
                    if l > best {
                        best = l;
                        bdist = i - cu;
                        if l == lim {
                            break;
                        }
                    }
                }
                let next = prev[cu & (WIN - 1)];
                if next != u32::MAX && next as usize >= cu {
                    break; // the slot was reused by a newer position: the chain ends here
                }
                c = next;
                left -= 1;
            }
            insert(&mut head, &mut prev, i);
        }
        if best >= MIN_MATCH {
            toks.push(MATCH | (best as u32) << 15 | (bdist - 1) as u32);
            for k in i + 1..(i + best).min(n.saturating_sub(MIN_MATCH - 1)) {
                insert(&mut head, &mut prev, k);
            }
            i += best;
        } else {
            toks.push(d[i] as u32);
            i += 1;
        }
    }
    toks
}

/// Huffman code lengths for `freq`, none longer than `limit`. Over-long trees are rebuilt from flattened
/// frequencies (halved, kept non-zero) until they fit: slightly worse than package-merge, much simpler.
fn lengths(freq: &[u32], limit: u32) -> Vec<u8> {
    let mut f = freq.to_vec();
    let mut len = vec![0u8; f.len()];
    loop {
        let mut syms: Vec<usize> = (0..f.len()).filter(|&s| f[s] > 0).collect();
        match syms.len() {
            0 => return len,
            1 => {
                len[syms[0]] = 1;
                return len;
            }
            _ => {}
        }
        syms.sort_by_key(|&s| f[s]);
        let m = syms.len();
        // two-queue construction: sorted leaves, then internal nodes in creation (= weight) order
        let mut w: Vec<u64> = syms.iter().map(|&s| f[s] as u64).collect();
        let mut parent = vec![0usize; 2 * m - 1];
        let (mut li, mut qi) = (0usize, m);
        for _ in 0..m - 1 {
            let mut take = || {
                if li < m && (qi >= w.len() || w[li] <= w[qi]) {
                    li += 1;
                    li - 1
                } else {
                    qi += 1;
                    qi - 1
                }
            };
            let (a, b) = (take(), take());
            let node = w.len();
            parent[a] = node;
            parent[b] = node;
            w.push(w[a] + w[b]);
        }
        let mut depth = vec![0u32; 2 * m - 1];
        for k in (0..2 * m - 2).rev() {
            depth[k] = depth[parent[k]] + 1;
        }
        if depth[..m].iter().all(|&d| d <= limit) {
            for (k, &s) in syms.iter().enumerate() {
                len[s] = depth[k] as u8;
            }
            return len;
        }
        for x in f.iter_mut().filter(|x| **x > 0) {
            *x = (*x >> 1).max(1);
        }
    }
}

/// Canonical codes for `len`, bit-reversed for LSB-first output.
fn codes(len: &[u8]) -> Vec<u16> {
    let mut count = [0u16; 16];
    for &l in len {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u16; 16];
    let mut code = 0u16;
    for b in 1..16 {
        code = (code + count[b - 1]) << 1;
        next[b] = code;
    }
    len.iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            c.reverse_bits() >> (16 - l)
        })
        .collect()
}

#[inline]
fn len_sym(l: usize) -> usize {
    LBASE.partition_point(|&b| b as usize <= l) - 1
}

#[inline]
fn dist_sym(d: usize) -> usize {
    DBASE.partition_point(|&b| b as usize <= d) - 1
}

/// Run-length code a code-length sequence with symbols 16 (repeat previous), 17 and 18 (zero runs):
/// (symbol, extra value) pairs.
fn rle(lens: &[u8]) -> Vec<(u8, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lens.len() {
        let l = lens[i];
        let mut run = 1;
        while i + run < lens.len() && lens[i + run] == l {
            run += 1;
        }
        i += run;
        if l == 0 {
            while run >= 11 {
                let r = run.min(138);
                out.push((18, (r - 11) as u8));
                run -= r;
            }
            if run >= 3 {
                out.push((17, (run - 3) as u8));
                run = 0;
            }
        } else {
            out.push((l, 0));
            run -= 1;
            while run >= 3 {
                let r = run.min(6);
                out.push((16, (r - 3) as u8));
                run -= r;
            }
        }
        for _ in 0..run {
            out.push((l, 0));
        }
    }
    out
}

fn block(o: &mut BitOut, toks: &[u32], last: bool) {
    let mut lf = [0u32; 286];
    let mut df = [0u32; 30];
    for &t in toks {
        if t & MATCH != 0 {
            lf[257 + len_sym(((t >> 15) & 0x1FF) as usize)] += 1;
            df[dist_sym((t & 0x7FFF) as usize + 1)] += 1;
        } else {
            lf[t as usize] += 1;
        }
    }
    lf[256] = 1;
    if df.iter().all(|&x| x == 0) {
        df[0] = 1; // some decoders reject an empty distance tree
    }
    let ll = lengths(&lf, 15);
    let dl = lengths(&df, 15);
    let hlit = 257.max(ll.iter().rposition(|&x| x > 0).unwrap_or(0) + 1);
    let hdist = 1.max(dl.iter().rposition(|&x| x > 0).unwrap_or(0) + 1);
    let mut all = ll[..hlit].to_vec();
    all.extend_from_slice(&dl[..hdist]);
    let runs = rle(&all);
    let mut cf = [0u32; 19];
    for &(s, _) in &runs {
        cf[s as usize] += 1;
    }
    let cl = lengths(&cf, 7);
    let cc = codes(&cl);
    let hclen = 4.max(CL_ORDER.iter().rposition(|&s| cl[s] > 0).unwrap_or(0) + 1);

    o.put(last as u32, 1);
    o.put(2, 2);
    o.put((hlit - 257) as u32, 5);
    o.put((hdist - 1) as u32, 5);
    o.put((hclen - 4) as u32, 4);
    for &s in &CL_ORDER[..hclen] {
        o.put(cl[s] as u32, 3);
    }
    for &(s, e) in &runs {
        o.put(cc[s as usize] as u32, cl[s as usize] as u32);
        match s {
            16 => o.put(e as u32, 2),
            17 => o.put(e as u32, 3),
            18 => o.put(e as u32, 7),
            _ => {}
        }
    }
    let lc = codes(&ll);
    let dc = codes(&dl);
    for &t in toks {
        if t & MATCH != 0 {
            let l = ((t >> 15) & 0x1FF) as usize;
            let d = (t & 0x7FFF) as usize + 1;
            let ls = len_sym(l);
            o.put(lc[257 + ls] as u32, ll[257 + ls] as u32);
            o.put((l - LBASE[ls] as usize) as u32, LEXT[ls] as u32);
            let ds = dist_sym(d);
            o.put(dc[ds] as u32, dl[ds] as u32);
            o.put((d - DBASE[ds] as usize) as u32, DEXT[ds] as u32);
        } else {
            o.put(lc[t as usize] as u32, ll[t as usize] as u32);
        }
    }
    o.put(lc[256] as u32, ll[256] as u32);
}

/// Raw DEFLATE stream for `data`.
pub fn deflate(data: &[u8], chain: usize) -> Vec<u8> {
    let toks = lz77(data, chain.max(1));
    let mut o = BitOut { buf: Vec::with_capacity(data.len() / 2 + 64), acc: 0, n: 0 };
    if toks.is_empty() {
        o.put(1, 1);
        o.put(1, 2); // one empty fixed-Huffman block: just end-of-block (code 0000000)
        o.put(0, 7);
    }
    let blocks: Vec<&[u32]> = toks.chunks(BLOCK).collect();
    for (k, b) in blocks.iter().enumerate() {
        block(&mut o, b, k + 1 == blocks.len());
    }
    o.flush();
    o.buf
}

pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for c in data.chunks(5552) {
        for &x in c {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// zlib stream (RFC 1950) for `data`.
pub fn zlib(data: &[u8], chain: usize) -> Vec<u8> {
    let mut z = vec![0x78, 0x01];
    z.extend_from_slice(&deflate(data, chain));
    z.extend_from_slice(&adler32(data).to_be_bytes());
    z
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(d: &[u8], chain: usize) -> usize {
        let z = deflate(d, chain);
        assert_eq!(crate::inflate::inflate(&z, d.len() + 1).unwrap(), d, "chain {chain}, {} bytes", d.len());
        z.len()
    }

    #[test]
    fn round_trips() {
        let mut s = 0x1234_5678u32;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s
        };
        let noise: Vec<u8> = (0..70_000).map(|_| rnd() as u8).collect();
        let text = b"the quick brown fox jumps over the lazy dog. ".repeat(3000);
        let skew: Vec<u8> = (0..200_000).map(|_| (rnd() % 7 * (rnd() % 3)) as u8).collect();
        let zeros = vec![0u8; 100_000];
        for d in [&b""[..], b"a", b"ab", b"abc", &noise, &text, &skew, &zeros] {
            for chain in [1, 8, 64] {
                round(d, chain);
            }
        }
        assert!(round(&text, 8) < text.len() / 50);
        assert!(round(&zeros, 8) < 400);
        assert!(round(&skew, 8) < skew.len() / 2);
    }

    #[test]
    fn long_code_limit_holds() {
        // Fibonacci frequencies force a degenerate tree far deeper than 15 levels
        let mut f = vec![0u32; 286];
        let (mut a, mut b) = (1u32, 1u32);
        for x in f.iter_mut().take(30) {
            *x = a;
            (a, b) = (b, a.saturating_add(b));
        }
        let l = lengths(&f, 15);
        assert!(l.iter().all(|&x| x <= 15));
        let kraft: f64 = l.iter().filter(|&&x| x > 0).map(|&x| 0.5f64.powi(x as i32)).sum();
        assert!(kraft <= 1.0 + 1e-12);
    }
}
