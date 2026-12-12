//! Small vector / matrix / noise toolkit. No dependencies.

use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};

pub const PI: f32 = std::f32::consts::PI;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[inline]
pub const fn v3(x: f32, y: f32, z: f32) -> V3 {
    V3 { x, y, z }
}

impl V3 {
    pub const ZERO: V3 = v3(0.0, 0.0, 0.0);
    pub const ONE: V3 = v3(1.0, 1.0, 1.0);
    pub const Y: V3 = v3(0.0, 1.0, 0.0);

    #[inline]
    pub fn splat(s: f32) -> V3 {
        v3(s, s, s)
    }
    #[inline]
    pub fn dot(self, o: V3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    #[inline]
    pub fn cross(self, o: V3) -> V3 {
        v3(self.y * o.z - self.z * o.y, self.z * o.x - self.x * o.z, self.x * o.y - self.y * o.x)
    }
    #[inline]
    pub fn len(self) -> f32 {
        self.dot(self).sqrt()
    }
    #[inline]
    pub fn norm(self) -> V3 {
        let l = self.len();
        if l > 1e-20 {
            self / l
        } else {
            v3(0.0, 1.0, 0.0)
        }
    }
    #[inline]
    pub fn min(self, o: V3) -> V3 {
        v3(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }
    #[inline]
    pub fn max(self, o: V3) -> V3 {
        v3(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }
    #[inline]
    pub fn max_c(self) -> f32 {
        self.x.max(self.y).max(self.z)
    }
    #[inline]
    pub fn lerp(self, o: V3, t: f32) -> V3 {
        self + (o - self) * t
    }
    #[inline]
    pub fn luma(self) -> f32 {
        0.2126 * self.x + 0.7152 * self.y + 0.0722 * self.z
    }
    #[inline]
    pub fn clamp01(self) -> V3 {
        v3(self.x.clamp(0.0, 1.0), self.y.clamp(0.0, 1.0), self.z.clamp(0.0, 1.0))
    }
    #[inline]
    pub fn map(self, f: impl Fn(f32) -> f32) -> V3 {
        v3(f(self.x), f(self.y), f(self.z))
    }
    #[inline]
    pub fn reflect(self, n: V3) -> V3 {
        self - n * (2.0 * self.dot(n))
    }
    /// Rotate around a unit axis (Rodrigues).
    pub fn rotate(self, axis: V3, ang: f32) -> V3 {
        let (s, c) = ang.sin_cos();
        self * c + axis.cross(self) * s + axis * (axis.dot(self) * (1.0 - c))
    }
}

impl Add for V3 {
    type Output = V3;
    #[inline]
    fn add(self, o: V3) -> V3 {
        v3(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for V3 {
    type Output = V3;
    #[inline]
    fn sub(self, o: V3) -> V3 {
        v3(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f32> for V3 {
    type Output = V3;
    #[inline]
    fn mul(self, s: f32) -> V3 {
        v3(self.x * s, self.y * s, self.z * s)
    }
}
impl Mul<V3> for V3 {
    type Output = V3;
    #[inline]
    fn mul(self, o: V3) -> V3 {
        v3(self.x * o.x, self.y * o.y, self.z * o.z)
    }
}
impl Div<f32> for V3 {
    type Output = V3;
    #[inline]
    fn div(self, s: f32) -> V3 {
        let r = 1.0 / s;
        v3(self.x * r, self.y * r, self.z * r)
    }
}
impl Neg for V3 {
    type Output = V3;
    #[inline]
    fn neg(self) -> V3 {
        v3(-self.x, -self.y, -self.z)
    }
}
impl AddAssign for V3 {
    #[inline]
    fn add_assign(&mut self, o: V3) {
        *self = *self + o;
    }
}
impl SubAssign for V3 {
    #[inline]
    fn sub_assign(&mut self, o: V3) {
        *self = *self - o;
    }
}
impl MulAssign<f32> for V3 {
    #[inline]
    fn mul_assign(&mut self, s: f32) {
        *self = *self * s;
    }
}

/// Column-major 4x4 matrix: m[col * 4 + row].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4 {
    pub m: [f32; 16],
}

impl Mat4 {
    pub const IDENTITY: Mat4 =
        Mat4 { m: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0] };

    #[inline]
    pub fn at(&self, r: usize, c: usize) -> f32 {
        self.m[c * 4 + r]
    }

    pub fn mul(&self, o: &Mat4) -> Mat4 {
        let mut m = [0.0; 16];
        for c in 0..4 {
            for r in 0..4 {
                let mut s = 0.0;
                for k in 0..4 {
                    s += self.at(r, k) * o.at(k, c);
                }
                m[c * 4 + r] = s;
            }
        }
        Mat4 { m }
    }

    pub fn translate(t: V3) -> Mat4 {
        let mut r = Mat4::IDENTITY;
        r.m[12] = t.x;
        r.m[13] = t.y;
        r.m[14] = t.z;
        r
    }

    pub fn scale(s: V3) -> Mat4 {
        let mut r = Mat4::IDENTITY;
        r.m[0] = s.x;
        r.m[5] = s.y;
        r.m[10] = s.z;
        r
    }

    pub fn rot_x(a: f32) -> Mat4 {
        let (s, c) = a.sin_cos();
        let mut r = Mat4::IDENTITY;
        r.m[5] = c;
        r.m[6] = s;
        r.m[9] = -s;
        r.m[10] = c;
        r
    }
    pub fn rot_y(a: f32) -> Mat4 {
        let (s, c) = a.sin_cos();
        let mut r = Mat4::IDENTITY;
        r.m[0] = c;
        r.m[2] = -s;
        r.m[8] = s;
        r.m[10] = c;
        r
    }
    pub fn rot_z(a: f32) -> Mat4 {
        let (s, c) = a.sin_cos();
        let mut r = Mat4::IDENTITY;
        r.m[0] = c;
        r.m[1] = s;
        r.m[4] = -s;
        r.m[5] = c;
        r
    }

    /// T * Rz * Ry * Rx * S, rotation in degrees.
    pub fn trs(t: V3, rot_deg: V3, s: V3) -> Mat4 {
        let d = PI / 180.0;
        Mat4::translate(t)
            .mul(&Mat4::rot_z(rot_deg.z * d))
            .mul(&Mat4::rot_y(rot_deg.y * d))
            .mul(&Mat4::rot_x(rot_deg.x * d))
            .mul(&Mat4::scale(s))
    }

    /// OpenGL-style right-handed perspective. Clip w = view depth (positive in front).
    pub fn perspective(fovy: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
        let f = 1.0 / (fovy * 0.5).tan();
        let mut m = [0.0; 16];
        m[0] = f / aspect;
        m[5] = f;
        m[10] = (far + near) / (near - far);
        m[11] = -1.0;
        m[14] = 2.0 * far * near / (near - far);
        Mat4 { m }
    }

    pub fn ortho(l: f32, r: f32, b: f32, t: f32, n: f32, f: f32) -> Mat4 {
        let mut m = Mat4::IDENTITY.m;
        m[0] = 2.0 / (r - l);
        m[5] = 2.0 / (t - b);
        m[10] = -2.0 / (f - n);
        m[12] = -(r + l) / (r - l);
        m[13] = -(t + b) / (t - b);
        m[14] = -(f + n) / (f - n);
        Mat4 { m }
    }

    pub fn look_at(eye: V3, target: V3, up: V3) -> Mat4 {
        let f = (target - eye).norm();
        let mut s = f.cross(up);
        if s.len() < 1e-6 {
            s = f.cross(v3(1.0, 0.0, 0.0));
        }
        let s = s.norm();
        let u = s.cross(f);
        let mut m = Mat4::IDENTITY.m;
        m[0] = s.x;
        m[4] = s.y;
        m[8] = s.z;
        m[1] = u.x;
        m[5] = u.y;
        m[9] = u.z;
        m[2] = -f.x;
        m[6] = -f.y;
        m[10] = -f.z;
        m[12] = -s.dot(eye);
        m[13] = -u.dot(eye);
        m[14] = f.dot(eye);
        Mat4 { m }
    }

    #[inline]
    pub fn point(&self, p: V3) -> V3 {
        let m = &self.m;
        v3(
            m[0] * p.x + m[4] * p.y + m[8] * p.z + m[12],
            m[1] * p.x + m[5] * p.y + m[9] * p.z + m[13],
            m[2] * p.x + m[6] * p.y + m[10] * p.z + m[14],
        )
    }

    #[inline]
    pub fn vector(&self, p: V3) -> V3 {
        let m = &self.m;
        v3(
            m[0] * p.x + m[4] * p.y + m[8] * p.z,
            m[1] * p.x + m[5] * p.y + m[9] * p.z,
            m[2] * p.x + m[6] * p.y + m[10] * p.z,
        )
    }

    #[inline]
    pub fn project(&self, p: V3) -> [f32; 4] {
        let m = &self.m;
        [
            m[0] * p.x + m[4] * p.y + m[8] * p.z + m[12],
            m[1] * p.x + m[5] * p.y + m[9] * p.z + m[13],
            m[2] * p.x + m[6] * p.y + m[10] * p.z + m[14],
            m[3] * p.x + m[7] * p.y + m[11] * p.z + m[15],
        ]
    }

    /// Inverse-transpose of the upper 3x3 applied to a normal (handles non-uniform scale).
    pub fn normal(&self, n: V3) -> V3 {
        let a = v3(self.m[0], self.m[1], self.m[2]);
        let b = v3(self.m[4], self.m[5], self.m[6]);
        let c = v3(self.m[8], self.m[9], self.m[10]);
        let (bc, ca, ab) = (b.cross(c), c.cross(a), a.cross(b));
        let det = a.dot(bc);
        let r = (bc * n.x + ca * n.y + ab * n.z) * det.signum();
        r.norm()
    }

    pub fn max_scale(&self) -> f32 {
        let a = v3(self.m[0], self.m[1], self.m[2]).len();
        let b = v3(self.m[4], self.m[5], self.m[6]).len();
        let c = v3(self.m[8], self.m[9], self.m[10]).len();
        a.max(b).max(c)
    }
}

// ---------- colour ----------

#[inline]
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
pub fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
pub fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---------- random / noise ----------

#[inline]
pub fn hash(mut x: u32) -> u32 {
    // PCG-ish integer hash
    x = x.wrapping_mul(747796405).wrapping_add(2891336453);
    let w = ((x >> ((x >> 28) + 4)) ^ x).wrapping_mul(277803737);
    (w >> 22) ^ w
}

#[inline]
pub fn hash2(a: u32, b: u32) -> u32 {
    hash(a ^ hash(b).wrapping_add(0x9e3779b9))
}

#[inline]
pub fn u01(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / 16777216.0)
}

/// Tiny sequential RNG.
#[derive(Clone)]
pub struct Rng(pub u32);
impl Rng {
    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> f32 {
        self.0 = hash(self.0.wrapping_add(0x6d2b79f5));
        u01(self.0)
    }
    pub fn sphere(&mut self) -> V3 {
        loop {
            let p = v3(self.next() * 2.0 - 1.0, self.next() * 2.0 - 1.0, self.next() * 2.0 - 1.0);
            if p.dot(p) <= 1.0 {
                return p;
            }
        }
    }
}

/// Smooth 1-D value noise in [-1, 1].
pub fn noise1(x: f32, seed: u32) -> f32 {
    let i = x.floor();
    let f = x - i;
    let a = u01(hash2(i as i32 as u32, seed)) * 2.0 - 1.0;
    let b = u01(hash2((i as i32 + 1) as u32, seed)) * 2.0 - 1.0;
    let t = f * f * (3.0 - 2.0 * f);
    a + (b - a) * t
}

/// Smooth 3-D value noise in [0, 1].
pub fn noise3(p: V3) -> f32 {
    let (ix, iy, iz) = (p.x.floor(), p.y.floor(), p.z.floor());
    let (fx, fy, fz) = (p.x - ix, p.y - iy, p.z - iz);
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let (ux, uy, uz) = (s(fx), s(fy), s(fz));
    // hash2(hash2(a, b), c) per corner, with the shared inner hashes computed once: 16 `hash` calls instead
    // of 32, bit-identical results
    const K: u32 = 0x9e37_79b9;
    let (a0, b0, c0) = (ix as i32 as u32, iy as i32 as u32, iz as i32 as u32);
    let (hb0, hb1) = (hash(b0).wrapping_add(K), hash(b0.wrapping_add(1)).wrapping_add(K));
    let (hc0, hc1) = (hash(c0).wrapping_add(K), hash(c0.wrapping_add(1)).wrapping_add(K));
    let a1 = a0.wrapping_add(1);
    let xy = [hash(a0 ^ hb0), hash(a1 ^ hb0), hash(a0 ^ hb1), hash(a1 ^ hb1)];
    let h = |k: usize, hc: u32| u01(hash(xy[k] ^ hc));
    let l = |a: f32, b: f32, t: f32| a + (b - a) * t;
    l(
        l(l(h(0, hc0), h(1, hc0), ux), l(h(2, hc0), h(3, hc0), ux), uy),
        l(l(h(0, hc1), h(1, hc1), ux), l(h(2, hc1), h(3, hc1), ux), uy),
        uz,
    )
}

pub fn halton(mut i: u32, base: u32) -> f32 {
    let mut f = 1.0;
    let mut r = 0.0;
    while i > 0 {
        f /= base as f32;
        r += f * (i % base) as f32;
        i /= base;
    }
    r
}

/// Cosine-weighted direction around unit normal n.
pub fn cosine_dir(n: V3, r1: f32, r2: f32) -> V3 {
    let a = if n.x.abs() > 0.9 { v3(0.0, 1.0, 0.0) } else { v3(1.0, 0.0, 0.0) };
    let t = a.cross(n).norm();
    let b = n.cross(t);
    let phi = 2.0 * PI * r1;
    let r = r2.sqrt();
    (t * (r * phi.cos()) + b * (r * phi.sin()) + n * (1.0 - r2).max(0.0).sqrt()).norm()
}

#[cfg(test)]
mod noise_tests {
    use super::*;

    /// The factored corner hashes must reproduce the original definition exactly.
    #[test]
    fn noise3_matches_reference() {
        let reference = |p: V3| {
            let (ix, iy, iz) = (p.x.floor(), p.y.floor(), p.z.floor());
            let (fx, fy, fz) = (p.x - ix, p.y - iy, p.z - iz);
            let s = |t: f32| t * t * (3.0 - 2.0 * t);
            let (ux, uy, uz) = (s(fx), s(fy), s(fz));
            let h = |dx: i32, dy: i32, dz: i32| {
                let (a, b, c) = ((ix as i32 + dx) as u32, (iy as i32 + dy) as u32, (iz as i32 + dz) as u32);
                u01(hash2(hash2(a, b), c))
            };
            let l = |a: f32, b: f32, t: f32| a + (b - a) * t;
            l(
                l(l(h(0, 0, 0), h(1, 0, 0), ux), l(h(0, 1, 0), h(1, 1, 0), ux), uy),
                l(l(h(0, 0, 1), h(1, 0, 1), ux), l(h(0, 1, 1), h(1, 1, 1), ux), uy),
                uz,
            )
        };
        let mut r = Rng(7);
        for _ in 0..20_000 {
            let p = v3(r.next() * 200.0 - 100.0, r.next() * 200.0 - 100.0, r.next() * 200.0 - 100.0);
            assert_eq!(noise3(p).to_bits(), reference(p).to_bits(), "{p:?}");
        }
    }
}
