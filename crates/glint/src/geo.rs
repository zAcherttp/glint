//! Meshes: geometry builders and an OBJ loader (glTF lives in `gltf.rs`). Normals are always analytic / outward.

use crate::glintfile::Val;
use crate::math::{v3, PI, V3};
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Geo {
    pub pos: Vec<V3>,
    pub nrm: Vec<V3>,
    pub tri: Vec<[u32; 3]>,
    pub center: V3,
    pub radius: f32,
    pub area: f32,
    /// per-vertex texture coordinates (empty = none; otherwise one per `pos`)
    pub uv: Vec<[f32; 2]>,
    /// per-triangle part index into `parts` (empty = one material for the whole mesh)
    pub part: Vec<u16>,
    /// materials that came with a model file (glTF); a mesh section without `material` uses them
    pub parts: Vec<Part>,
}

/// A material carried by a model file: plain PBR factors, no textures.
#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    pub base: V3,
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: V3,
    /// UV set the textures use (`TEXCOORD_n`)
    pub uv_set: u8,
    /// decoded textures (PNG or baseline JPEG)
    pub maps: crate::scene::Maps,
}

impl Geo {
    fn vert(&mut self, p: V3, n: V3) -> u32 {
        self.pos.push(p);
        self.nrm.push(n.norm());
        (self.pos.len() - 1) as u32
    }
    fn tri(&mut self, a: u32, b: u32, c: u32) {
        self.tri.push([a, b, c]);
    }
    pub(crate) fn push_vert(&mut self, p: V3, n: V3) -> u32 {
        self.vert(p, n)
    }
    pub(crate) fn push_tri(&mut self, a: u32, b: u32, c: u32) {
        self.tri(a, b, c)
    }
    /// Flat quad a-b-c-d with a fixed normal.
    fn quad(&mut self, a: V3, b: V3, c: V3, d: V3, n: V3) {
        let i = self.vert(a, n);
        self.vert(b, n);
        self.vert(c, n);
        self.vert(d, n);
        self.tri(i, i + 1, i + 2);
        self.tri(i, i + 2, i + 3);
    }
    pub fn finish(mut self) -> Geo {
        if self.pos.is_empty() {
            return self;
        }
        let (mut lo, mut hi) = (V3::splat(f32::MAX), V3::splat(f32::MIN));
        for p in &self.pos {
            lo = lo.min(*p);
            hi = hi.max(*p);
        }
        self.center = (lo + hi) * 0.5;
        self.radius = self.pos.iter().map(|p| (*p - self.center).len()).fold(0.0, f32::max);
        self.area = self
            .tri
            .iter()
            .map(|t| {
                let (a, b, c) = (self.pos[t[0] as usize], self.pos[t[1] as usize], self.pos[t[2] as usize]);
                (b - a).cross(c - a).len() * 0.5
            })
            .sum();
        self
    }
}

pub fn cube(w: f32, h: f32, d: f32) -> Geo {
    let (x, y, z) = (w * 0.5, h * 0.5, d * 0.5);
    let mut g = Geo::default();
    let c = |a: f32, b: f32, cc: f32| v3(a, b, cc);
    g.quad(c(x, -y, -z), c(x, y, -z), c(x, y, z), c(x, -y, z), v3(1.0, 0.0, 0.0));
    g.quad(c(-x, -y, z), c(-x, y, z), c(-x, y, -z), c(-x, -y, -z), v3(-1.0, 0.0, 0.0));
    g.quad(c(-x, y, -z), c(-x, y, z), c(x, y, z), c(x, y, -z), v3(0.0, 1.0, 0.0));
    g.quad(c(-x, -y, z), c(-x, -y, -z), c(x, -y, -z), c(x, -y, z), v3(0.0, -1.0, 0.0));
    g.quad(c(-x, -y, z), c(x, -y, z), c(x, y, z), c(-x, y, z), v3(0.0, 0.0, 1.0));
    g.quad(c(x, -y, -z), c(-x, -y, -z), c(-x, y, -z), c(x, y, -z), v3(0.0, 0.0, -1.0));
    g.finish()
}

/// Generic grid surface: f(u, v) -> (pos, normal), u,v in [0,1].
fn grid(nu: usize, nv: usize, f: impl Fn(f32, f32) -> (V3, V3)) -> Geo {
    let mut g = Geo::default();
    for j in 0..=nv {
        for i in 0..=nu {
            let (p, n) = f(i as f32 / nu as f32, j as f32 / nv as f32);
            g.vert(p, n);
        }
    }
    let row = (nu + 1) as u32;
    for j in 0..nv as u32 {
        for i in 0..nu as u32 {
            let a = j * row + i;
            g.tri(a, a + 1, a + row + 1);
            g.tri(a, a + row + 1, a + row);
        }
    }
    g
}

fn merge(mut a: Geo, b: Geo) -> Geo {
    let off = a.pos.len() as u32;
    a.pos.extend(b.pos);
    a.nrm.extend(b.nrm);
    a.tri.extend(b.tri.into_iter().map(|t| [t[0] + off, t[1] + off, t[2] + off]));
    a
}

pub fn sphere(r: f32, seg: usize) -> Geo {
    let seg = seg.max(6);
    grid(seg, seg / 2, |u, v| {
        let (th, ph) = (u * 2.0 * PI, v * PI);
        let n = v3(ph.sin() * th.cos(), -ph.cos(), ph.sin() * th.sin());
        (n * r, n)
    })
    .finish()
}

pub fn torus(big: f32, r: f32, seg: usize, sides: usize) -> Geo {
    grid(seg.max(6), sides.max(4), |u, v| {
        let (a, b) = (u * 2.0 * PI, v * 2.0 * PI);
        let ring = v3(a.cos(), 0.0, a.sin());
        let n = ring * b.cos() + v3(0.0, b.sin(), 0.0);
        (ring * big + n * r, n)
    })
    .finish()
}

fn disc(r: f32, y: f32, seg: usize, up: bool) -> Geo {
    let mut g = Geo::default();
    let n = v3(0.0, if up { 1.0 } else { -1.0 }, 0.0);
    let c = g.vert(v3(0.0, y, 0.0), n);
    for i in 0..=seg {
        let a = i as f32 / seg as f32 * 2.0 * PI;
        g.vert(v3(a.cos() * r, y, a.sin() * r), n);
    }
    for i in 0..seg as u32 {
        g.tri(c, c + 1 + i, c + 2 + i);
    }
    g
}

pub fn cylinder(r: f32, h: f32, seg: usize) -> Geo {
    let seg = seg.max(6);
    let side = grid(seg, 1, |u, v| {
        let a = u * 2.0 * PI;
        let n = v3(a.cos(), 0.0, a.sin());
        (n * r + v3(0.0, (v - 0.5) * h, 0.0), n)
    });
    merge(merge(side, disc(r, h * 0.5, seg, true)), disc(r, -h * 0.5, seg, false)).finish()
}

pub fn cone(r: f32, h: f32, seg: usize) -> Geo {
    let seg = seg.max(6);
    let l = (r * r + h * h).sqrt();
    let side = grid(seg, 1, |u, v| {
        let a = u * 2.0 * PI;
        let n = v3(a.cos() * h / l, r / l, a.sin() * h / l);
        let rr = r * (1.0 - v);
        (v3(a.cos() * rr, -h * 0.5 + v * h, a.sin() * rr), n)
    });
    merge(side, disc(r, -h * 0.5, seg, false)).finish()
}

pub fn plane(w: f32, d: f32) -> Geo {
    let mut g = Geo::default();
    let (x, z) = (w * 0.5, d * 0.5);
    g.quad(v3(-x, 0.0, z), v3(x, 0.0, z), v3(x, 0.0, -z), v3(-x, 0.0, -z), V3::Y);
    g.finish()
}

pub fn capsule(r: f32, h: f32, seg: usize) -> Geo {
    let seg = seg.max(6);
    let half = seg / 2 + (seg / 2) % 2; // even number of latitude bands
    grid(seg, half + 1, |u, v| {
        // v in [0,1] over half+1 bands; the extra band is the cylinder.
        let bands = (half + 1) as f32;
        let k = v * bands;
        let hb = half as f32 / 2.0;
        let (ph, yoff) = if k <= hb {
            (k / half as f32 * PI, -h * 0.5)
        } else if k >= hb + 1.0 {
            ((k - 1.0) / half as f32 * PI, h * 0.5)
        } else {
            (PI * 0.5, -h * 0.5 + (k - hb) * h)
        };
        let th = u * 2.0 * PI;
        let n = v3(ph.sin() * th.cos(), -ph.cos(), ph.sin() * th.sin());
        (n * r + v3(0.0, yoff, 0.0), n)
    })
    .finish()
}

/// Revolve a (radius, y) profile around Y. Flat-shaded per profile segment.
pub fn lathe(profile: &[(f32, f32)], seg: usize) -> Geo {
    let seg = seg.max(6);
    let mut g = Geo::default();
    for k in 0..profile.len().saturating_sub(1) {
        let (r0, y0) = profile[k];
        let (r1, y1) = profile[k + 1];
        let n2 = (y1 - y0, -(r1 - r0)); // outward for bottom-to-top profiles
        for i in 0..seg {
            let a0 = i as f32 / seg as f32 * 2.0 * PI;
            let a1 = (i + 1) as f32 / seg as f32 * 2.0 * PI;
            let am = (a0 + a1) * 0.5;
            let n = v3(am.cos() * n2.0, n2.1, am.sin() * n2.0);
            let p = |r: f32, y: f32, a: f32| v3(a.cos() * r, y, a.sin() * r);
            g.quad(p(r0, y0, a0), p(r1, y1, a0), p(r1, y1, a1), p(r0, y0, a1), n);
        }
    }
    g.finish()
}

/// Extrude a closed 2-D (x, y) polygon along Z by `depth`, with caps.
pub fn extrude(profile: &[(f32, f32)], depth: f32) -> Geo {
    let mut g = Geo::default();
    let n = profile.len();
    if n < 3 {
        return g;
    }
    let cen = profile.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0 / n as f32, a.1 + p.1 / n as f32));
    let z = depth * 0.5;
    for k in 0..n {
        let (a, b) = (profile[k], profile[(k + 1) % n]);
        let mut nn = v3(b.1 - a.1, -(b.0 - a.0), 0.0);
        let mid = v3((a.0 + b.0) * 0.5 - cen.0, (a.1 + b.1) * 0.5 - cen.1, 0.0);
        if nn.dot(mid) < 0.0 {
            nn = -nn;
        }
        g.quad(v3(a.0, a.1, -z), v3(b.0, b.1, -z), v3(b.0, b.1, z), v3(a.0, a.1, z), nn);
    }
    for (zz, nz) in [(z, 1.0), (-z, -1.0)] {
        let c = g.vert(v3(cen.0, cen.1, zz), v3(0.0, 0.0, nz));
        for k in 0..=n {
            let p = profile[k % n];
            g.vert(v3(p.0, p.1, zz), v3(0.0, 0.0, nz));
        }
        for k in 0..n as u32 {
            g.tri(c, c + 1 + k, c + 2 + k);
        }
    }
    g.finish()
}

/// Curve along +X, centred on the origin.
#[derive(Clone, Copy, Debug)]
pub enum Curve {
    Line(f32),
    /// length, sag: y = sag * (1 - u^2), u in [-1, 1]
    Arc(f32, f32),
}

impl Curve {
    fn len(&self) -> f32 {
        match *self {
            Curve::Line(l) | Curve::Arc(l, _) => l,
        }
    }
    /// s in [0,1] -> (point, tangent)
    fn eval(&self, s: f32) -> (V3, V3) {
        let l = self.len();
        let x = (s - 0.5) * l;
        match *self {
            Curve::Line(_) => (v3(x, 0.0, 0.0), v3(1.0, 0.0, 0.0)),
            Curve::Arc(_, sag) => {
                let u = s * 2.0 - 1.0;
                let dy = sag * (-2.0 * u) * (2.0 / l);
                (v3(x, sag * (1.0 - u * u), 0.0), v3(1.0, dy, 0.0).norm())
            }
        }
    }
}

/// Sweep a closed profile of (z, y) points along a curve on +X.
/// `taper` = fraction of length at the start (-X end) that narrows to a point.
pub fn sweep(profile: &[(f32, f32)], curve: Curve, twist_deg: f32, taper: f32) -> Geo {
    let mut g = Geo::default();
    let n = profile.len();
    if n < 3 {
        return g;
    }
    let steps = 96usize;
    let cen = profile.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0 / n as f32, a.1 + p.1 / n as f32));
    let frame = |s: f32| {
        let (c, t) = curve.eval(s);
        let b = (V3::Y - t * t.dot(V3::Y)).norm();
        let z = t.cross(b);
        let scale = if taper > 0.0 && s < taper { (s / taper).powf(0.55) } else { 1.0 };
        let tw = twist_deg.to_radians() * s;
        (c, t, b, z, scale, tw)
    };
    let place = |f: &(V3, V3, V3, V3, f32, f32), p: (f32, f32)| {
        let (c, _, b, z, s, tw) = *f;
        let (sn, cs) = tw.sin_cos();
        let (a, bb) = (p.0 * cs - p.1 * sn, p.0 * sn + p.1 * cs);
        c + z * (a * s) + b * (bb * s)
    };
    for i in 0..steps {
        let s0 = i as f32 / steps as f32;
        let s1 = (i + 1) as f32 / steps as f32;
        let (f0, f1) = (frame(s0), frame(s1));
        let fm = frame((s0 + s1) * 0.5);
        for k in 0..n {
            let (pa, pb) = (profile[k], profile[(k + 1) % n]);
            let mut n2 = (pb.1 - pa.1, -(pb.0 - pa.0));
            let mid = ((pa.0 + pb.0) * 0.5 - cen.0, (pa.1 + pb.1) * 0.5 - cen.1);
            if n2.0 * mid.0 + n2.1 * mid.1 < 0.0 {
                n2 = (-n2.0, -n2.1);
            }
            let (sn, cs) = fm.5.sin_cos();
            let n2 = (n2.0 * cs - n2.1 * sn, n2.0 * sn + n2.1 * cs);
            let nn = fm.3 * n2.0 + fm.2 * n2.1;
            g.quad(place(&f0, pa), place(&f1, pa), place(&f1, pb), place(&f0, pb), nn);
        }
    }
    // cap at the +X end
    let fe = frame(1.0);
    let c = g.vert(place(&fe, cen), fe.1);
    for k in 0..=n {
        g.vert(place(&fe, profile[k % n]), fe.1);
    }
    for k in 0..n as u32 {
        g.tri(c, c + 1 + k, c + 2 + k);
    }
    g.finish()
}

pub fn load_obj(path: &Path) -> Result<Geo, String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut vs, mut vns) = (Vec::new(), Vec::new());
    let mut g = Geo::default();
    let fix = |i: i64, len: usize| -> usize {
        if i < 0 {
            (len as i64 + i) as usize
        } else {
            (i - 1) as usize
        }
    };
    for line in src.lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") => {
                let f: Vec<f32> = it.filter_map(|x| x.parse().ok()).collect();
                if f.len() >= 3 {
                    vs.push(v3(f[0], f[1], f[2]));
                }
            }
            Some("vn") => {
                let f: Vec<f32> = it.filter_map(|x| x.parse().ok()).collect();
                if f.len() >= 3 {
                    vns.push(v3(f[0], f[1], f[2]));
                }
            }
            Some("f") => {
                let mut corners = Vec::new();
                for c in it {
                    let mut parts = c.split('/');
                    let vi: i64 = parts.next().and_then(|x| x.parse().ok()).ok_or("bad face")?;
                    let _vt = parts.next();
                    let ni: Option<i64> = parts.next().and_then(|x| x.parse().ok());
                    let p = *vs.get(fix(vi, vs.len())).ok_or("face index out of range")?;
                    let n = ni.and_then(|n| vns.get(fix(n, vns.len())).copied());
                    corners.push((p, n));
                }
                for k in 1..corners.len().saturating_sub(1) {
                    let (a, b, c) = (corners[0], corners[k], corners[k + 1]);
                    let flat = (b.0 - a.0).cross(c.0 - a.0).norm();
                    let i = g.vert(a.0, a.1.unwrap_or(flat));
                    g.vert(b.0, b.1.unwrap_or(flat));
                    g.vert(c.0, c.1.unwrap_or(flat));
                    g.tri(i, i + 1, i + 2);
                }
            }
            _ => {}
        }
    }
    Ok(g.finish())
}

fn pts2(v: &Val) -> Vec<(f32, f32)> {
    match v {
        Val::List(l) => l.iter().filter(|p| p.len() >= 2).map(|p| (p[0], p[1])).collect(),
        _ => Vec::new(),
    }
}

/// Load a model file by extension: `.glb` / `.gltf` or OBJ.
pub fn load_model(p: &Path) -> Result<Geo, String> {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "glb" || ext == "gltf" {
        crate::gltf::load(p)
    } else {
        load_obj(p)
    }
}

/// Build geometry from a `.glint` value: a builder call or a model path string.
pub fn build(v: &Val, dir: &Path, warn: &mut Vec<String>) -> Geo {
    let num = |a: &[Val], i: usize, d: f32| a.get(i).and_then(Val::num).unwrap_or(d);
    match v {
        Val::Str(path) => match load_model(&dir.join(path)) {
            Ok(g) => g,
            Err(e) => {
                warn.push(format!("model: {e}"));
                cube(0.1, 0.1, 0.1)
            }
        },
        Val::Call(name, a) => match name.as_str() {
            "box" => cube(num(a, 0, 1.0), num(a, 1, 1.0), num(a, 2, 1.0)),
            "sphere" => sphere(num(a, 0, 0.5), num(a, 1, 32.0) as usize),
            "torus" => torus(num(a, 0, 1.0), num(a, 1, 0.25), num(a, 2, 48.0) as usize, num(a, 3, 16.0) as usize),
            "cylinder" => cylinder(num(a, 0, 0.5), num(a, 1, 1.0), num(a, 2, 32.0) as usize),
            "cone" => cone(num(a, 0, 0.5), num(a, 1, 1.0), num(a, 2, 32.0) as usize),
            "plane" => plane(num(a, 0, 10.0), num(a, 1, 10.0)),
            "capsule" => capsule(num(a, 0, 0.25), num(a, 1, 1.0), num(a, 2, 24.0) as usize),
            "lathe" => lathe(&a.first().map(pts2).unwrap_or_default(), num(a, 1, 32.0) as usize).finish(),
            "extrude" => extrude(&a.first().map(pts2).unwrap_or_default(), num(a, 1, 0.1)),
            "gear" => gear(
                num(a, 0, 12.0) as usize,
                num(a, 1, 0.5),
                num(a, 2, 0.08),
                num(a, 3, 0.06),
                num(a, 4, 0.0),
                num(a, 5, 0.0) as usize,
            ),
            "sweep" => {
                let prof = a.first().map(pts2).unwrap_or_default();
                let curve = match a.get(1) {
                    Some(Val::Call(c, ca)) if c == "arc" => Curve::Arc(num(ca, 0, 1.0), num(ca, 1, 0.0)),
                    Some(Val::Call(c, ca)) if c == "line" => Curve::Line(num(ca, 0, 1.0)),
                    Some(other) => Curve::Line(other.num().unwrap_or(1.0)),
                    None => Curve::Line(1.0),
                };
                sweep(&prof, curve, num(a, 2, 0.0), num(a, 3, 0.0))
            }
            other => {
                warn.push(format!("unknown geometry builder `{other}`, using box"));
                cube(0.1, 0.1, 0.1)
            }
        },
        _ => {
            warn.push("geometry must be a builder call or a \"file.obj\" / \"file.glb\" path".into());
            cube(0.1, 0.1, 0.1)
        }
    }
}

/// Spur gear in the XY plane, extruded along Z. `tooth` = tooth height; `hole` = axle hole radius (0 = none).
/// Tooth pitch matches for gears of equal `radius / teeth`, so such pairs mesh.
/// Spur gear in the XY plane, centred on the origin, `depth` thick along Z. With `spokes > 1` the web
/// between hub and rim is cut into `spokes` arms (rim, hub and arms get their own walls).
pub fn gear(teeth: usize, radius: f32, depth: f32, tooth: f32, hole: f32, spokes: usize) -> Geo {
    let teeth = teeth.max(3);
    let (r_root, r_tip) = (radius - tooth * 0.5, radius + tooth * 0.5);
    // per tooth: root, rise, tip, fall (trapezoid teeth)
    let mut outline = Vec::with_capacity(teeth * 4);
    for i in 0..teeth {
        let a0 = i as f32 / teeth as f32 * 2.0 * PI;
        let step = 2.0 * PI / teeth as f32;
        for (f, r) in [(0.0, r_root), (0.18, r_tip), (0.45, r_tip), (0.63, r_root)] {
            let a = a0 + f * step;
            outline.push((a.cos() * r, a.sin() * r));
        }
    }
    let z = depth * 0.5;
    let mut g = Geo::default();
    let n = outline.len();
    // side walls
    for k in 0..n {
        let (a, b) = (outline[k], outline[(k + 1) % n]);
        let mut nn = v3(b.1 - a.1, -(b.0 - a.0), 0.0);
        let mid = v3((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5, 0.0);
        if nn.dot(mid) < 0.0 {
            nn = -nn;
        }
        g.quad(v3(a.0, a.1, -z), v3(b.0, b.1, -z), v3(b.0, b.1, z), v3(a.0, a.1, z), nn);
    }
    let hole = hole.max(0.0);
    // spoked: faces only on the rim band and the hub; otherwise one ring from the hole to the outline
    let spoked = spokes > 1 && r_root > hole * 2.0 + depth;
    let rim_in = r_root - (r_root * 0.16).max(tooth * 0.6);
    let hub = (hole + r_root * 0.12).max(hole * 1.8).min(rim_in * 0.6);
    let inner = if spoked { rim_in } else { hole };
    for (zz, nz) in [(z, 1.0), (-z, -1.0)] {
        let nrm = v3(0.0, 0.0, nz);
        for k in 0..n {
            let (a, b) = (outline[k], outline[(k + 1) % n]);
            let (aa, ab) = (a.1.atan2(a.0), b.1.atan2(b.0));
            let ia = (aa.cos() * inner, aa.sin() * inner);
            let ib = (ab.cos() * inner, ab.sin() * inner);
            g.quad(v3(ia.0, ia.1, zz), v3(a.0, a.1, zz), v3(b.0, b.1, zz), v3(ib.0, ib.1, zz), nrm);
        }
    }
    // cylindrical walls: inward-facing (hole, rim inside) or outward (hub outside)
    let wall = |g: &mut Geo, r: f32, zh: f32, out: bool| {
        let seg = 40;
        for k in 0..seg {
            let a0 = k as f32 / seg as f32 * 2.0 * PI;
            let a1 = (k + 1) as f32 / seg as f32 * 2.0 * PI;
            let am = (a0 + a1) * 0.5;
            let s = if out { 1.0 } else { -1.0 };
            let nn = v3(am.cos() * s, am.sin() * s, 0.0);
            let p = |a: f32, zz: f32| v3(a.cos() * r, a.sin() * r, zz);
            g.quad(p(a0, -zh), p(a1, -zh), p(a1, zh), p(a0, zh), nn);
        }
    };
    if inner > 0.0 {
        wall(&mut g, inner, z, false);
    }
    if spoked {
        // hub: thicker than the web so it reads as a boss
        let zh = z * 1.25;
        wall(&mut g, hub, zh, true);
        if hole > 0.0 {
            wall(&mut g, hole, zh, false);
        }
        let seg = 40;
        for (zz, nz) in [(zh, 1.0), (-zh, -1.0)] {
            for k in 0..seg {
                let a0 = k as f32 / seg as f32 * 2.0 * PI;
                let a1 = (k + 1) as f32 / seg as f32 * 2.0 * PI;
                let p = |a: f32, r: f32| v3(a.cos() * r, a.sin() * r, zz);
                g.quad(p(a0, hole), p(a0, hub), p(a1, hub), p(a1, hole), v3(0.0, 0.0, nz));
            }
        }
        // arms: slightly thinner than the rim, tapering toward the rim
        let za = z * 0.7;
        for s in 0..spokes {
            let a = (s as f32 + 0.5) / spokes as f32 * 2.0 * PI;
            let (d, t) = (v3(a.cos(), a.sin(), 0.0), v3(-a.sin(), a.cos(), 0.0));
            let (w0, w1) = (hub * 0.55, hub * 0.35);
            let (r0, r1) = (hub * 0.9, rim_in + 0.01);
            let c = |r: f32, w: f32, zz: f32| d * r + t * w + v3(0.0, 0.0, zz);
            for (zz, nz) in [(za, 1.0), (-za, -1.0)] {
                g.quad(c(r0, -w0, zz), c(r1, -w1, zz), c(r1, w1, zz), c(r0, w0, zz), v3(0.0, 0.0, nz));
            }
            for side in [-1.0f32, 1.0] {
                let (p0, p1) = (c(r0, side * w0, 0.0), c(r1, side * w1, 0.0));
                let e = p1 - p0;
                let mut nn = v3(-e.y, e.x, 0.0).norm();
                if nn.dot(t * side) < 0.0 {
                    nn = -nn;
                }
                g.quad(
                    p0 + v3(0.0, 0.0, -za),
                    p1 + v3(0.0, 0.0, -za),
                    p1 + v3(0.0, 0.0, za),
                    p0 + v3(0.0, 0.0, za),
                    nn,
                );
            }
        }
    }
    g.finish()
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Every triangle's stored normals should point the same way as the outward direction
    /// from the mesh centre (true for these convex builders).
    fn outward(g: &Geo) -> bool {
        g.tri.iter().all(|t| {
            let p = (g.pos[t[0] as usize] + g.pos[t[1] as usize] + g.pos[t[2] as usize]) / 3.0;
            let n = g.nrm[t[0] as usize] + g.nrm[t[1] as usize] + g.nrm[t[2] as usize];
            n.dot(p - g.center) >= -1e-4
        })
    }

    #[test]
    fn builders_have_outward_normals() {
        assert!(outward(&cube(1.0, 2.0, 3.0)));
        assert!(outward(&sphere(1.0, 16)));
        assert!(outward(&cylinder(1.0, 2.0, 16)));
        assert!(outward(&capsule(0.5, 1.0, 16)));
        let blade = sweep(&[(0.0, 0.1), (0.02, 0.0), (0.0, -0.1), (-0.02, 0.0)], Curve::Line(1.0), 0.0, 0.0);
        assert!(!blade.tri.is_empty());
    }
}
