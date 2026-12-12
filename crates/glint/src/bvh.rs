//! Bounding volume hierarchy over world-space triangles, rebuilt every frame (scenes here are a few thousand
//! triangles: a binned-SAH build takes well under a millisecond). Rays use it where screen-space data runs
//! out: reflections that leave the screen or hit something hidden from the camera.

use crate::math::{v3, V3};

/// A triangle with what shading at a hit needs: vertex normals, object-space positions (procedural patterns)
/// and UVs, all interpolated with the hit's barycentrics.
#[derive(Clone, Copy)]
pub struct Tri {
    pub v0: V3,
    pub e1: V3,
    pub e2: V3,
    pub n: [V3; 3],
    pub op: [V3; 3],
    pub uv: [[f32; 2]; 3],
    pub mat: u16,
}

#[derive(Clone, Copy)]
struct Node {
    lo: V3,
    hi: V3,
    /// leaf: first triangle; inner: index of the left child (the right one follows it)
    first: u32,
    /// triangles in a leaf, 0 for an inner node
    count: u32,
}

#[derive(Default)]
pub struct Bvh {
    nodes: Vec<Node>,
    pub tris: Vec<Tri>,
}

/// A ray hit: distance, barycentrics of v1 and v2, triangle index.
#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub t: f32,
    pub u: f32,
    pub v: f32,
    pub tri: usize,
}

impl Hit {
    /// Interpolate a per-vertex attribute at the hit.
    pub fn lerp3(&self, a: [V3; 3]) -> V3 {
        a[0] * (1.0 - self.u - self.v) + a[1] * self.u + a[2] * self.v
    }
}

const LEAF: usize = 4;
const BINS: usize = 12;

fn grow(lo: &mut V3, hi: &mut V3, p: V3) {
    *lo = lo.min(p);
    *hi = hi.max(p);
}

fn area(lo: V3, hi: V3) -> f32 {
    let d = (hi - lo).max(V3::ZERO);
    d.x * d.y + d.y * d.z + d.z * d.x
}

fn axis(v: V3, a: usize) -> f32 {
    match a {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

impl Bvh {
    /// Rebuild over `tris` (taken; the old storage is reused).
    pub fn build(&mut self, tris: Vec<Tri>) {
        self.tris = tris;
        self.nodes.clear();
        if self.tris.is_empty() {
            return;
        }
        let n = self.tris.len();
        let bounds: Vec<(V3, V3, V3)> = self
            .tris
            .iter()
            .map(|t| {
                let (a, b, c) = (t.v0, t.v0 + t.e1, t.v0 + t.e2);
                let (lo, hi) = (a.min(b).min(c), a.max(b).max(c));
                (lo, hi, (lo + hi) * 0.5)
            })
            .collect();
        let mut idx: Vec<u32> = (0..n as u32).collect();
        self.nodes.reserve(2 * n / LEAF + 1);
        self.nodes.push(Node { lo: V3::ZERO, hi: V3::ZERO, first: 0, count: 0 });
        // (node, start, end) work list
        let mut work = vec![(0usize, 0usize, n)];
        while let Some((ni, s, e)) = work.pop() {
            let (mut lo, mut hi) = (V3::splat(f32::INFINITY), V3::splat(f32::NEG_INFINITY));
            let (mut clo, mut chi) = (lo, hi);
            for &k in &idx[s..e] {
                let b = bounds[k as usize];
                lo = lo.min(b.0);
                hi = hi.max(b.1);
                grow(&mut clo, &mut chi, b.2);
            }
            self.nodes[ni].lo = lo;
            self.nodes[ni].hi = hi;
            let count = e - s;
            let split = if count <= LEAF { None } else { sah_split(&idx[s..e], &bounds, clo, chi, area(lo, hi)) };
            let Some((ax, cut)) = split else {
                self.nodes[ni].first = s as u32;
                self.nodes[ni].count = count as u32;
                continue;
            };
            // partition by bin
            let (cl, ch) = (axis(clo, ax), axis(chi, ax));
            let scale = BINS as f32 / (ch - cl);
            let bin = |k: u32| (((axis(bounds[k as usize].2, ax) - cl) * scale) as usize).min(BINS - 1);
            let mut m = s;
            for j in s..e {
                if bin(idx[j]) < cut {
                    idx.swap(j, m);
                    m += 1;
                }
            }
            if m == s || m == e {
                m = s + count / 2; // degenerate split: halve the range
            }
            let left = self.nodes.len();
            self.nodes.push(Node { lo, hi, first: 0, count: 0 });
            self.nodes.push(Node { lo, hi, first: 0, count: 0 });
            self.nodes[ni].first = left as u32;
            self.nodes[ni].count = 0;
            work.push((left, s, m));
            work.push((left + 1, m, e));
        }
        let tris = std::mem::take(&mut self.tris);
        self.tris = idx.iter().map(|&k| tris[k as usize]).collect();
    }

    /// Nearest hit along `o + d * t` for `t` in (tmin, tmax).
    pub fn trace(&self, o: V3, d: V3, tmin: f32, tmax: f32) -> Option<Hit> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = v3(1.0 / d.x, 1.0 / d.y, 1.0 / d.z);
        let mut best: Option<Hit> = None;
        let mut tmax = tmax;
        let mut stack = [0u32; 64];
        let mut sp = 0;
        let mut ni = 0usize;
        loop {
            let node = self.nodes[ni];
            if node.count > 0 {
                let first = node.first as usize;
                for (k, tri) in self.tris[first..first + node.count as usize].iter().enumerate() {
                    let k = first + k;
                    if let Some((t, u, v)) = intersect(tri, o, d, tmin, tmax) {
                        tmax = t;
                        best = Some(Hit { t, u, v, tri: k });
                    }
                }
            } else {
                let (a, b) = (node.first as usize, node.first as usize + 1);
                let ta = slab(&self.nodes[a], o, inv, tmax);
                let tb = slab(&self.nodes[b], o, inv, tmax);
                // visit the nearer child first, push the other
                let (near, far, tn, tf) = if ta <= tb { (a, b, ta, tb) } else { (b, a, tb, ta) };
                if tn < f32::INFINITY {
                    if tf < f32::INFINITY && sp < stack.len() {
                        stack[sp] = far as u32;
                        sp += 1;
                    }
                    ni = near;
                    continue;
                }
            }
            // pop, skipping nodes a closer hit has beaten since they were pushed
            let mut next = None;
            while sp > 0 {
                sp -= 1;
                let c = stack[sp] as usize;
                if slab(&self.nodes[c], o, inv, tmax) < f32::INFINITY {
                    next = Some(c);
                    break;
                }
            }
            match next {
                Some(c) => ni = c,
                None => break,
            }
        }
        best
    }
}

/// Entry distance into the node's box, or infinity on a miss / beyond `tmax`.
#[inline]
fn slab(n: &Node, o: V3, inv: V3, tmax: f32) -> f32 {
    let t1 = (n.lo - o) * inv;
    let t2 = (n.hi - o) * inv;
    let tn = t1.min(t2).x.max(t1.min(t2).y).max(t1.min(t2).z).max(0.0);
    let tf = t1.max(t2).x.min(t1.max(t2).y).min(t1.max(t2).z).min(tmax);
    if tn <= tf {
        tn
    } else {
        f32::INFINITY
    }
}

/// Möller-Trumbore, both faces.
#[inline]
fn intersect(t: &Tri, o: V3, d: V3, tmin: f32, tmax: f32) -> Option<(f32, f32, f32)> {
    let p = d.cross(t.e2);
    let det = t.e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - t.v0;
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(t.e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let tt = t.e2.dot(q) * inv;
    (tt > tmin && tt < tmax).then_some((tt, u, v))
}

/// Best binned-SAH split of `idx`: (axis, first bin of the right side), or `None` when a leaf is cheaper.
fn sah_split(idx: &[u32], bounds: &[(V3, V3, V3)], clo: V3, chi: V3, parent: f32) -> Option<(usize, usize)> {
    let mut best: Option<(f32, usize, usize)> = None;
    for ax in 0..3 {
        let (cl, ch) = (axis(clo, ax), axis(chi, ax));
        if ch - cl < 1e-9 {
            continue;
        }
        let scale = BINS as f32 / (ch - cl);
        let empty = (V3::splat(f32::INFINITY), V3::splat(f32::NEG_INFINITY));
        let mut bins = [(empty.0, empty.1, 0u32); BINS];
        for &k in idx {
            let b = bounds[k as usize];
            let j = (((axis(b.2, ax) - cl) * scale) as usize).min(BINS - 1);
            bins[j].0 = bins[j].0.min(b.0);
            bins[j].1 = bins[j].1.max(b.1);
            bins[j].2 += 1;
        }
        // sweep: right-side areas/counts from the back, then left from the front
        let mut right = [(0.0f32, 0u32); BINS];
        let (mut lo, mut hi, mut c) = (empty.0, empty.1, 0);
        for j in (1..BINS).rev() {
            lo = lo.min(bins[j].0);
            hi = hi.max(bins[j].1);
            c += bins[j].2;
            right[j] = (area(lo, hi), c);
        }
        let (mut lo, mut hi, mut c) = (empty.0, empty.1, 0);
        for j in 1..BINS {
            lo = lo.min(bins[j - 1].0);
            hi = hi.max(bins[j - 1].1);
            c += bins[j - 1].2;
            if c == 0 || right[j].1 == 0 {
                continue;
            }
            let cost = area(lo, hi) * c as f32 + right[j].0 * right[j].1 as f32;
            if best.is_none_or(|b| cost < b.0) {
                best = Some((cost, ax, j));
            }
        }
    }
    let (cost, ax, j) = best?;
    // leaf cost = intersect every triangle; inner = traversal + children (relative to the parent area)
    (cost < parent * idx.len() as f32 - parent * 0.5).then_some((ax, j))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad_soup(n: usize) -> Vec<Tri> {
        let mut s = 7u32;
        let mut r = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s as f32 / u32::MAX as f32) * 10.0 - 5.0
        };
        (0..n)
            .map(|_| {
                let a = v3(r(), r(), r());
                let b = a + v3(r(), r(), r()) * 0.1;
                let c = a + v3(r(), r(), r()) * 0.1;
                Tri { v0: a, e1: b - a, e2: c - a, n: [V3::Y; 3], op: [a, b, c], uv: [[0.0; 2]; 3], mat: 0 }
            })
            .collect()
    }

    #[test]
    fn matches_brute_force() {
        let tris = quad_soup(3000);
        let mut bvh = Bvh::default();
        bvh.build(tris.clone());
        let mut s = 99u32;
        let mut r = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s as f32 / u32::MAX as f32) * 2.0 - 1.0
        };
        let mut hits = 0;
        for _ in 0..4000 {
            let o = v3(r() * 6.0, r() * 6.0, r() * 6.0);
            let d = v3(r(), r(), r()).norm();
            let brute =
                tris.iter().filter_map(|t| intersect(t, o, d, 1e-4, 100.0)).map(|h| h.0).fold(f32::INFINITY, f32::min);
            let got = bvh.trace(o, d, 1e-4, 100.0).map_or(f32::INFINITY, |h| h.t);
            assert!(brute == got || (brute - got).abs() < 1e-4, "brute {brute} bvh {got}");
            hits += brute.is_finite() as u32;
        }
        assert!(hits > 100, "only {hits} rays hit: test is too weak");
    }
}
