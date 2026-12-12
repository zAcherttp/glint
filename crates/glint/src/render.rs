//! CPU renderer: raster G-buffer -> shadows -> SSAO + SSGI -> deferred lighting -> TAA -> particles -> bloom
//! -> tonemap/grade. Output is a display-encoded [0,1] RGB buffer.

use crate::math::*;
use crate::scene::*;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

/// Stage timer. wasm32-unknown-unknown has no clock (`std::time::Instant::now` panics there), so in the
/// browser the stage timings read zero.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
struct Instant;
#[cfg(target_arch = "wasm32")]
impl Instant {
    fn now() -> Instant {
        Instant
    }
    fn elapsed(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
}

pub const BG: u16 = u16::MAX;
const SHADOW_SIZE: usize = 512;
const AO_SAMPLES: usize = 6;

// ---------- parallel rows ----------

/// Worker threads (the calling thread included): every logical CPU up to 16, or `GLINT_THREADS`.
/// Read once: every parallel pass asks, and an environment lookup allocates and takes a process-wide lock.
pub fn threads() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(n) = std::env::var("GLINT_THREADS").ok().and_then(|v| v.parse::<usize>().ok()) {
            return n.clamp(1, 64);
        }
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(16)
    })
}

/// Run `f(y, row)` for every row of `buf` (width `w`) across threads.
pub fn par_rows<T: Send>(buf: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    let n = threads();
    let h = buf.len() / w.max(1);
    if n <= 1 || h < 16 {
        for (y, row) in buf.chunks_mut(w).enumerate() {
            f(y, row);
        }
        return;
    }
    const RPC: usize = 2; // rows per task
    let tasks = h.div_ceil(RPC);
    let base = SendPtr(buf.as_mut_ptr());
    let len = buf.len();
    crate::pool::global().run(tasks, &|t| {
        let y0 = t * RPC;
        let y1 = ((t + 1) * RPC).min(h);
        let (s, e) = (y0 * w, (y1 * w).min(len));
        // SAFETY: tasks cover disjoint row ranges of `buf`, which stays mutably borrowed until `run` returns.
        let chunk = unsafe { std::slice::from_raw_parts_mut(base.get().add(s), e - s) };
        for (k, row) in chunk.chunks_mut(w).enumerate() {
            f(y0 + k, row);
        }
    });
}

struct SendPtr<T>(*mut T);
impl<T> Clone for SendPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for SendPtr<T> {}
// SAFETY: only used to hand disjoint sub-slices to pool tasks.
unsafe impl<T> Send for SendPtr<T> {}
unsafe impl<T> Sync for SendPtr<T> {}
impl<T> SendPtr<T> {
    #[inline]
    fn get(self) -> *mut T {
        self.0
    }
}

// ---------- rasteriser core ----------

/// Rasterise rows `ry0..ry1` of a screen-space triangle. Vertices are (x, y, 1/w).
/// Calls f(px, py, perspective-correct barycentrics, view depth).
#[inline]
fn raster_rows(
    w: usize,
    ry0: usize,
    ry1: usize,
    v: [(f32, f32, f32); 3],
    mut f: impl FnMut(usize, usize, [f32; 3], f32),
) {
    let [a, b, c] = v;
    let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    if area.abs() < 1e-9 || !area.is_finite() {
        return;
    }
    let inv = 1.0 / area;
    let minx = a.0.min(b.0).min(c.0).floor().max(0.0) as i64;
    let maxx = (a.0.max(b.0).max(c.0).ceil() as i64).min(w as i64 - 1);
    let miny = (a.1.min(b.1).min(c.1).floor().max(0.0) as i64).max(ry0 as i64);
    let maxy = (a.1.max(b.1).max(c.1).ceil() as i64).min(ry1 as i64 - 1);
    if minx > maxx || miny > maxy {
        return;
    }
    // each barycentric is linear in x along a row: l = k + s * x. Solving l >= -eps for all three gives the
    // row's covered span; scan that (one pixel of slack each side, the exact test below still decides)
    let e = [(c, b), (a, c)];
    for py in miny..=maxy {
        let y = py as f32 + 0.5;
        let (mut lo, mut hi) = (minx as f32, maxx as f32 + 1.0);
        let mut span = |k: f32, s: f32| {
            if s.abs() < 1e-12 {
                if k < -1e-6 {
                    hi = lo - 1.0;
                }
            } else if s > 0.0 {
                lo = lo.max((-1e-6 - k) / s);
            } else {
                hi = hi.min((-1e-6 - k) / s);
            }
        };
        let mut ks = [0.0f32; 2];
        let mut ss = [0.0f32; 2];
        for (j, (p, q)) in e.iter().enumerate() {
            ss[j] = -(p.1 - q.1) * inv;
            ks[j] = ((p.0 - q.0) * (y - q.1) + (p.1 - q.1) * q.0) * inv;
            span(ks[j], ss[j]);
        }
        // l2 = 1 - l0 - l1
        span(1.0 - ks[0] - ks[1], -ss[0] - ss[1]);
        if lo > hi || lo.is_nan() || hi.is_nan() {
            continue;
        }
        let x0 = ((lo - 0.5).floor() as i64 - 1).max(minx);
        let x1 = ((hi - 0.5).ceil() as i64 + 1).min(maxx);
        for px in x0..=x1 {
            // the edge functions are linear along the row: l = k + s * x
            let x = px as f32 + 0.5;
            let l0 = ks[0] + ss[0] * x;
            let l1 = ks[1] + ss[1] * x;
            let l2 = 1.0 - l0 - l1;
            if l0 < -1e-6 || l1 < -1e-6 || l2 < -1e-6 {
                continue;
            }
            let q = [l0 * a.2, l1 * b.2, l2 * c.2];
            let s = q[0] + q[1] + q[2];
            if s <= 0.0 {
                continue;
            }
            let r = 1.0 / s;
            f(px as usize, py as usize, [q[0] * r, q[1] * r, q[2] * r], r);
        }
    }
}

#[derive(Clone, Copy)]
struct CV {
    c: [f32; 4],
    wp: V3,
    n: V3,
    op: V3,
    uv: [f32; 2],
    /// world position at the previous frame
    pp: V3,
}

fn lerp_cv(a: &CV, b: &CV, t: f32) -> CV {
    let mut c = [0.0; 4];
    for i in 0..4 {
        c[i] = a.c[i] + (b.c[i] - a.c[i]) * t;
    }
    let uv = [a.uv[0] + (b.uv[0] - a.uv[0]) * t, a.uv[1] + (b.uv[1] - a.uv[1]) * t];
    CV { c, wp: a.wp.lerp(b.wp, t), n: a.n.lerp(b.n, t), op: a.op.lerp(b.op, t), uv, pp: a.pp.lerp(b.pp, t) }
}

/// Sutherland-Hodgman against w >= near.
fn clip_near(tri: [CV; 3], near: f32, out: &mut Vec<CV>) {
    out.clear();
    for i in 0..3 {
        let (a, b) = (&tri[i], &tri[(i + 1) % 3]);
        let (ia, ib) = (a.c[3] >= near, b.c[3] >= near);
        if ia {
            out.push(*a);
        }
        if ia != ib {
            let t = (near - a.c[3]) / (b.c[3] - a.c[3]);
            out.push(lerp_cv(a, b, t));
        }
    }
}

// ---------- buffers ----------

#[derive(Default)]
pub struct GBuf {
    pub depth: Vec<f32>,
    pub pos: Vec<V3>,
    pub nrm: Vec<V3>,
    pub opos: Vec<V3>,
    /// texture coordinates (meshes with UVs; 0 elsewhere)
    pub uv: Vec<[f32; 2]>,
    pub mat: Vec<u16>,
    /// world position of the same surface point one frame earlier (moving meshes); motion vectors and
    /// TAA reprojection come from it
    pub prev: Vec<V3>,
    /// visibility buffer: triangle (index into `tris`) and perspective-correct barycentrics per pixel
    tid: Vec<u32>,
    bc: Vec<[f32; 3]>,
    tris: Vec<STri>,
    bins: Bins,
    /// vertex-stage scratch: world positions, normals, last-frame positions, clipped polygon
    vs: (Vec<V3>, Vec<V3>, Vec<V3>, Vec<CV>),
}

/// A screen-space triangle after the vertex stage: clipped vertices, screen positions (x, y, 1/w), material,
/// normal-map frame, covered rows.
#[derive(Clone, Copy)]
struct STri {
    v: [CV; 3],
    s: [(f32, f32, f32); 3],
    mat: u16,
    bump: Option<(V3, V3)>,
    y0: u32,
    y1: u32,
}

/// Triangles binned by row band as one flat list (counting sort): `idx[start[b]..start[b + 1]]` are band b's
/// triangles in submission order. One array instead of a list per band, so it stops reallocating once it has
/// grown to the scene's size.
#[derive(Default)]
struct Bins {
    start: Vec<u32>,
    cur: Vec<u32>,
    idx: Vec<u32>,
}

impl Bins {
    /// Bin items `0..n`, item k covering bands `range(k)` (inclusive) of `nb`.
    fn build(&mut self, nb: usize, n: usize, range: impl Fn(usize) -> Option<(usize, usize)>) {
        self.start.clear();
        self.start.resize(nb + 1, 0);
        for k in 0..n {
            if let Some((b0, b1)) = range(k) {
                for b in b0..=b1 {
                    self.start[b + 1] += 1;
                }
            }
        }
        for b in 0..nb {
            self.start[b + 1] += self.start[b];
        }
        self.cur.clear();
        self.cur.extend_from_slice(&self.start[..nb]);
        self.idx.resize(self.start[nb] as usize, 0);
        for k in 0..n {
            if let Some((b0, b1)) = range(k) {
                for b in b0..=b1 {
                    self.idx[self.cur[b] as usize] = k as u32;
                    self.cur[b] += 1;
                }
            }
        }
    }

    fn band(&self, b: usize) -> &[u32] {
        &self.idx[self.start[b] as usize..self.start[b + 1] as usize]
    }
}

/// Rows per raster band: each band is one pool task that rasterises the triangles binned to it.
const BAND: usize = 8;

struct ShadowMap {
    depth: Vec<f32>,
    texel: f32,
    /// world -> (map x pixel, map y pixel, light-space depth): the map is orthographic, so this is affine;
    /// three rows of (weights, offset) replace a 4x4 projection plus a view transform per lookup
    rows: [(V3, f32); 3],
}

impl ShadowMap {
    #[inline]
    fn map(&self, p: V3) -> (f32, f32, f32) {
        let [x, y, d] = self.rows;
        (x.0.dot(p) + x.1, y.0.dot(p) + y.1, d.0.dot(p) + d.1)
    }
}

#[derive(Clone)]
struct Particle {
    p: V3,
    v: V3,
    age: f32,
    life: f32,
    cfg: usize,
    seed: u32,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Times {
    pub raster: f32,
    pub shadow: f32,
    pub ao: f32,
    pub light: f32,
    pub taa: f32,
    pub post: f32,
}

pub struct Renderer {
    pub w: usize,
    pub h: usize,
    /// pixel height / pixel width
    pub pixel_aspect: f32,
    g: GBuf,
    aogi: Vec<(f32, V3)>,
    refl: Vec<(V3, f32)>,
    vol_half: Vec<(V3, f32, f32)>,
    /// half-resolution AO/GI and reflections, with the depth and normal of the pixel each was traced at
    half_aogi: Vec<(f32, V3)>,
    half_refl: Vec<(V3, f32)>,
    half_key: Vec<(f32, V3)>,
    /// TAA scratch: the lit frame in YCoCg
    ycc: Vec<V3>,
    /// reused every frame so the steady state does not touch the heap
    prev_world: Vec<Mat4>,
    fe: FrameEval,
    shadow_scratch: ShadowScratch,
    post_scratch: PostScratch,
    /// per material: one baked period of its `caustics` pattern this frame (empty for other materials)
    caustic_tabs: Vec<Vec<f32>>,
    sdf_hits: Vec<Option<SdfHit>>,
    gl: GBuf,
    shadow_maps: Vec<Option<ShadowMap>>,
    shadow_keys: Vec<u64>,
    lit: Vec<V3>,
    hist: Vec<V3>,
    hist_next: Vec<V3>,
    hist_valid: bool,
    hdr: Vec<V3>,
    pub out: Vec<V3>,
    /// screen-space motion per pixel since the previous frame
    vel: Vec<(f32, f32)>,
    prev_vp: Mat4,
    frame: u32,
    particles: Vec<Particle>,
    emit_acc: Vec<f32>,
    /// one solver per `[fire]` section
    fires: Vec<crate::fire::FireSim>,
    rng: Rng,
    pub times: Times,
    /// cheaper sampling (half the AO/GI rays; TAA hides the extra noise). The live loop's frame-budget
    /// governor sets it before it lowers the resolution.
    pub lite: bool,
}

impl Renderer {
    pub fn new(w: usize, h: usize, pixel_aspect: f32) -> Renderer {
        let mut r = Renderer {
            w: 0,
            h: 0,
            pixel_aspect,
            g: GBuf::default(),
            aogi: Vec::new(),
            refl: Vec::new(),
            vol_half: Vec::new(),
            half_aogi: Vec::new(),
            half_refl: Vec::new(),
            half_key: Vec::new(),
            ycc: Vec::new(),
            prev_world: Vec::new(),
            fe: FrameEval::default(),
            shadow_scratch: ShadowScratch::default(),
            post_scratch: PostScratch::default(),
            caustic_tabs: Vec::new(),
            sdf_hits: Vec::new(),
            gl: GBuf::default(),
            shadow_maps: Vec::new(),
            shadow_keys: Vec::new(),
            lit: Vec::new(),
            hist: Vec::new(),
            hist_next: Vec::new(),
            hist_valid: false,
            hdr: Vec::new(),
            out: Vec::new(),
            vel: Vec::new(),
            prev_vp: Mat4::IDENTITY,
            frame: 0,
            particles: Vec::new(),
            emit_acc: Vec::new(),
            fires: Vec::new(),
            rng: Rng(12345),
            times: Times::default(),
            lite: false,
        };
        r.resize(w, h, pixel_aspect);
        r
    }

    pub fn resize(&mut self, w: usize, h: usize, pixel_aspect: f32) {
        let (w, h) = (w.max(4), h.max(4));
        self.pixel_aspect = pixel_aspect;
        if w == self.w && h == self.h {
            return;
        }
        self.w = w;
        self.h = h;
        let n = w * h;
        self.g = GBuf {
            depth: vec![f32::INFINITY; n],
            pos: vec![V3::ZERO; n],
            nrm: vec![V3::ZERO; n],
            opos: vec![V3::ZERO; n],
            uv: vec![[0.0; 2]; n],
            mat: vec![BG; n],
            prev: vec![V3::ZERO; n],
            ..GBuf::default()
        };
        self.vel = vec![(0.0, 0.0); n];
        self.aogi = vec![(1.0, V3::ZERO); n];
        self.refl = vec![(V3::ZERO, 0.0); n];
        self.sdf_hits = vec![None; n];
        self.lit = vec![V3::ZERO; n];
        self.hist = vec![V3::ZERO; n];
        self.hist_next = vec![V3::ZERO; n];
        self.hdr = vec![V3::ZERO; n];
        self.out = vec![V3::ZERO; n];
        self.hist_valid = false;
    }

    /// Drop temporal history (scene change).
    pub fn reset(&mut self) {
        self.hist_valid = false;
        self.particles.clear();
        self.emit_acc.clear();
        self.fires.clear();
    }

    pub fn camera(&self, scene: &Scene, fe: &FrameEval) -> (Mat4, Mat4) {
        let aspect = self.w as f32 / (self.h as f32 * self.pixel_aspect);
        let proj = Mat4::perspective(scene.camera.fov.to_radians(), aspect, scene.camera.near, scene.camera.far);
        let view = Mat4::look_at(fe.eye, fe.target, scene.camera.up);
        (view, proj.mul(&view))
    }

    pub fn render(&mut self, scene: &Scene, t: f32, dt: f32) {
        let cfg = &scene.render;
        let mut fe = std::mem::take(&mut self.fe);
        scene.eval_into(t, &mut fe);
        self.step_fires(scene, &mut fe, t, dt);
        let (_, vp) = self.camera(scene, &fe);
        let (w, h) = (self.w, self.h);
        let jitter = if cfg.taa {
            let k = self.frame % 16 + 1;
            (halton(k, 2) - 0.5, halton(k, 3) - 0.5)
        } else {
            (0.0, 0.0)
        };

        // 1. shadows
        let t0 = Instant::now();
        // shadow maps are rebuilt only when a caster or the light moved
        let mut shadows = std::mem::take(&mut self.shadow_maps);
        shadows.resize_with(fe.lights.len(), || None);
        self.shadow_keys.resize(fe.lights.len(), 0);
        let casters = caster_key(scene, &fe);
        for (i, l) in fe.lights.iter().enumerate() {
            if !l.shadow || l.kind == LightKind::Point {
                shadows[i] = None;
                continue;
            }
            let key = hash2(casters, hash2(l.dir.x.to_bits() ^ l.dir.y.to_bits().rotate_left(11), l.dir.z.to_bits()))
                as u64
                | 1;
            if shadows[i].is_none() || self.shadow_keys[i] != key {
                let old = shadows[i].take();
                shadows[i] = Some(build_shadow(scene, &fe, l.dir, old, &mut self.shadow_scratch));
                self.shadow_keys[i] = key;
            }
        }
        self.times.shadow = ms(t0);

        // 2. raster
        let t0 = Instant::now();
        // node transforms one frame back, for motion vectors
        let mut prev_world = std::mem::take(&mut self.prev_world);
        if dt > 0.0 {
            scene.world_into(t - dt, &mut prev_world);
        } else {
            prev_world.clear();
            prev_world.extend_from_slice(&fe.world);
        }
        raster_gbuf(&mut self.g, w, h, scene, &fe, &prev_world, &vp, jitter, false);
        let has_glass = scene.materials.iter().any(|m| m.transmission > 0.0);
        if has_glass {
            if self.gl.depth.len() != w * h {
                self.gl = GBuf {
                    depth: vec![0.0; w * h],
                    pos: vec![V3::ZERO; w * h],
                    nrm: vec![V3::ZERO; w * h],
                    opos: vec![V3::ZERO; w * h],
                    uv: vec![[0.0; 2]; w * h],
                    mat: vec![BG; w * h],
                    prev: vec![V3::ZERO; w * h],
                    ..GBuf::default()
                };
            }
            raster_gbuf(&mut self.gl, w, h, scene, &fe, &prev_world, &vp, jitter, true);
        }
        self.prev_world = prev_world;
        if !fe.sdfs.is_empty() {
            let aspect = w as f32 / (h as f32 * self.pixel_aspect);
            march_sdfs(&mut self.g, &mut self.sdf_hits, w, h, scene, &fe, aspect, jitter);
        }
        // screen-space motion (pixels since last frame): camera and mesh motion together
        if self.hist_valid {
            let (g, pvp) = (&self.g, self.prev_vp);
            par_rows(&mut self.vel, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let i = y * w + x;
                    *o = if g.mat[i] == BG {
                        (0.0, 0.0)
                    } else {
                        match (to_screen(&vp, g.pos[i], w, h), to_screen(&pvp, g.prev[i], w, h)) {
                            (Some(a), Some(b)) => (a.0 - b.0, a.1 - b.1),
                            _ => (0.0, 0.0),
                        }
                    };
                }
            });
        } else {
            self.vel.iter_mut().for_each(|v| *v = (0.0, 0.0));
        }
        self.times.raster = ms(t0);

        // 3. AO + GI and reflections, traced at half resolution: one pixel of each 2x2 block, rotating per
        // frame so TAA sees all four, then upsampled with depth- and normal-aware weights (4x fewer rays)
        let t0 = Instant::now();
        let do_ao = cfg.ao > 0.0 || (self.hist_valid && cfg.gi > 0.0);
        let do_ssr = cfg.ssr > 0.0 && self.hist_valid;
        if do_ao || do_ssr {
            let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
            let (ox, oy) = ((self.frame & 1) as usize, ((self.frame >> 1) & 1) as usize);
            let at = move |hx: usize, hy: usize| ((hx * 2 + ox).min(w - 1), (hy * 2 + oy).min(h - 1));
            let g = &self.g;
            self.half_key.resize(hw * hh, (f32::INFINITY, V3::ZERO));
            self.half_aogi.resize(hw * hh, (1.0, V3::ZERO));
            self.half_refl.resize(hw * hh, (V3::ZERO, 0.0));
            let hist = &self.hist;
            let frame = self.frame;
            let hv = self.hist_valid && cfg.gi > 0.0;
            let radius = cfg.ao_radius;
            let n = if self.lite { AO_SAMPLES / 2 } else { AO_SAMPLES };
            let (pvp, eye) = (self.prev_vp, fe.eye);
            // one pass traces everything a half-res pixel needs (each pass costs a pool hand-off)
            let (ap, rp) = (SendPtr(self.half_aogi.as_mut_ptr()), SendPtr(self.half_refl.as_mut_ptr()));
            par_rows(&mut self.half_key, hw, |hy, row| {
                for (hx, o) in row.iter_mut().enumerate() {
                    let (x, y) = at(hx, hy);
                    let i = y * w + x;
                    *o = if g.mat[i] == BG { (f32::INFINITY, V3::ZERO) } else { (g.depth[i], g.nrm[i]) };
                    let k = hy * hw + hx;
                    // SAFETY: the three half-res buffers share a layout; row hy belongs to this task alone.
                    unsafe {
                        if do_ao {
                            *ap.get().add(k) = ao_gi(g, hist, hv, &vp, w, h, x, y, radius, frame, n);
                        }
                        if do_ssr {
                            *rp.get().add(k) = ssr(scene, g, hist, &vp, &pvp, eye, w, h, x, y, frame);
                        }
                    }
                }
            });
            // joint bilateral upsample: bilinear weights times depth and normal agreement
            let key = &self.half_key;
            let weights = move |x: usize, y: usize| -> [(usize, f32); 4] {
                let i = y * w + x;
                let (z, n) = if g.mat[i] == BG { (f32::INFINITY, V3::ZERO) } else { (g.depth[i], g.nrm[i]) };
                let fx = ((x as f32 - ox as f32) * 0.5).clamp(0.0, (hw - 1) as f32);
                let fy = ((y as f32 - oy as f32) * 0.5).clamp(0.0, (hh - 1) as f32);
                let (x0, y0) = (fx as usize, fy as usize);
                let (x1, y1) = ((x0 + 1).min(hw - 1), (y0 + 1).min(hh - 1));
                let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                let mut out = [
                    (y0 * hw + x0, (1.0 - tx) * (1.0 - ty)),
                    (y0 * hw + x1, tx * (1.0 - ty)),
                    (y1 * hw + x0, (1.0 - tx) * ty),
                    (y1 * hw + x1, tx * ty),
                ];
                let mut sum = 0.0;
                for (k, wt) in out.iter_mut() {
                    let (zz, nn) = key[*k];
                    let agree = if z.is_finite() && zz.is_finite() {
                        // ~exp(-20 dz) without the exp: 1 / (1 + 20 dz)^2
                        let dz = 1.0 / (1.0 + 20.0 * (z - zz).abs() / z.max(1e-3));
                        let nd = n.dot(nn).max(0.0);
                        (dz * dz) * (nd * nd) * (nd * nd)
                    } else if z.is_finite() != zz.is_finite() {
                        0.0
                    } else {
                        1.0
                    };
                    *wt = *wt * agree + 1e-5 * *wt;
                    sum += *wt;
                }
                let inv = 1.0 / sum.max(1e-12);
                out.iter_mut().for_each(|(_, wt)| *wt *= inv);
                out
            };
            if !do_ao {
                self.aogi.iter_mut().for_each(|r| *r = (1.0, V3::ZERO));
            }
            if !do_ssr {
                self.refl.iter_mut().for_each(|r| *r = (V3::ZERO, 0.0));
            }
            // one pass fills both: the weights are computed once per pixel
            let (ha, hr) = (&self.half_aogi, &self.half_refl);
            let rp = SendPtr(self.refl.as_mut_ptr());
            par_rows(&mut self.aogi, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let wts = weights(x, y);
                    if do_ao {
                        let (mut a, mut gi) = (0.0, V3::ZERO);
                        for &(k, wt) in &wts {
                            a += ha[k].0 * wt;
                            gi += ha[k].1 * wt;
                        }
                        *o = (a, gi);
                    }
                    if do_ssr {
                        let (mut c, mut k) = (V3::ZERO, 0.0);
                        for &(j, wt) in &wts {
                            c += hr[j].0 * wt;
                            k += hr[j].1 * wt;
                        }
                        // SAFETY: `refl` has the same layout as `aogi`; this row is only touched by this task.
                        unsafe { *rp.get().add(y * w + x) = (c, k) };
                    }
                }
            });
        } else {
            self.aogi.iter_mut().for_each(|r| *r = (1.0, V3::ZERO));
            self.refl.iter_mut().for_each(|r| *r = (V3::ZERO, 0.0));
        }
        self.times.ao = ms(t0);

        // 4. lighting
        let t0 = Instant::now();
        // caustics tile with period 1 in (u, v): bake one period per material instead of evaluating the
        // iteration at every pixel (koi's floor covers most of the frame)
        self.caustic_tabs.resize_with(scene.materials.len(), Vec::new);
        for (m, tab) in scene.materials.iter().zip(&mut self.caustic_tabs) {
            let Pattern::Caustics { speed, .. } = m.pattern else {
                tab.clear();
                continue;
            };
            let tt = fe.t * speed;
            tab.resize(CAUSTIC_N * CAUSTIC_N, 0.0);
            par_rows(tab, CAUSTIC_N, |j, row| {
                let v = (j as f32 + 0.5) / CAUSTIC_N as f32;
                for (i, o) in row.iter_mut().enumerate() {
                    *o = caustic((i as f32 + 0.5) / CAUSTIC_N as f32, v, tt);
                }
            });
        }
        {
            let caus = &self.caustic_tabs;
            let g = &self.g;
            let aogi = &self.aogi;
            let refl = &self.refl;
            let frame = self.frame;
            let fe = &fe;
            let shadows = &shadows;
            // background pixels get the sky in the same pass when the preset shows one
            let sky = scene.env.sky_background.then(|| cam_basis(scene, fe, w as f32 / (h as f32 * self.pixel_aspect)));
            par_rows(&mut self.lit, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let i = y * w + x;
                    *o = match &sky {
                        Some(basis) if g.mat[i] == BG => {
                            let nx = ((x as f32 + 0.5) / w as f32) * 2.0 - 1.0;
                            let ny = 1.0 - ((y as f32 + 0.5) / h as f32) * 2.0;
                            sky_color(scene, fe, (basis.fwd + basis.rx * nx + basis.uy * ny).norm())
                        }
                        _ => shade(scene, fe, shadows, g, aogi, refl, caus, &vp, w, h, i, frame),
                    };
                }
            });
        }
        if has_glass {
            let (g, gl, fe, caus) = (&self.g, &self.gl, &fe, &self.caustic_tabs);
            par_rows(&mut self.lit, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let i = y * w + x;
                    if gl.mat[i] != BG && gl.depth[i] < g.depth[i] {
                        *o = glass(scene, fe, gl, caus, i, *o);
                    }
                }
            });
        }
        if scene.env.volume.density > 0.0 {
            let (g, fe, sh) = (&self.g, &fe, &shadows);
            let basis = cam_basis(scene, fe, w as f32 / (h as f32 * self.pixel_aspect));
            let frame = self.frame;
            // march at half resolution (one pixel of each 2x2 block, rotating per frame so TAA sees them
            // all), then upsample with depth-aware bilinear weights
            let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
            self.vol_half.resize(hw * hh, (V3::ZERO, 1.0, 0.0));
            let (ox, oy) = ((frame & 1) as usize, ((frame >> 1) & 1) as usize);
            par_rows(&mut self.vol_half, hw, |hy, row| {
                for (hx, o) in row.iter_mut().enumerate() {
                    let (x, y) = ((hx * 2 + ox).min(w - 1), (hy * 2 + oy).min(h - 1));
                    let (s, t) = volume(scene, fe, sh, g, &basis, x, y, w, h, frame);
                    *o = (s, t, g.depth[y * w + x]);
                }
            });
            let vh = &self.vol_half;
            par_rows(&mut self.lit, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let z = g.depth[y * w + x];
                    let fx = ((x as f32 - 0.5) * 0.5).clamp(0.0, (hw - 1) as f32);
                    let fy = ((y as f32 - 0.5) * 0.5).clamp(0.0, (hh - 1) as f32);
                    let (x0, y0) = (fx as usize, fy as usize);
                    let (x1, y1) = ((x0 + 1).min(hw - 1), (y0 + 1).min(hh - 1));
                    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                    let (mut s, mut t, mut wsum) = (V3::ZERO, 0.0f32, 0.0f32);
                    for (xx, yy, bw) in [
                        (x0, y0, (1.0 - tx) * (1.0 - ty)),
                        (x1, y0, tx * (1.0 - ty)),
                        (x0, y1, (1.0 - tx) * ty),
                        (x1, y1, tx * ty),
                    ] {
                        let (ss, tt, zz) = vh[yy * hw + xx];
                        let dz = if z.is_finite() && zz.is_finite() {
                            (z - zz).abs() / z.max(1e-3)
                        } else if z.is_finite() != zz.is_finite() {
                            1.0
                        } else {
                            0.0
                        };
                        let wt = bw * (-dz * 20.0).exp() + 1e-4;
                        s += ss * wt;
                        t += tt * wt;
                        wsum += wt;
                    }
                    *o = *o * (t / wsum) + s / wsum;
                }
            });
        }
        self.times.light = ms(t0);

        // 5. TAA
        let t0 = Instant::now();
        if cfg.taa && self.hist_valid {
            let lit = &self.lit;
            self.ycc.resize(w * h, V3::ZERO);
            par_rows(&mut self.ycc, w, |y, row| {
                for (o, &c) in row.iter_mut().zip(&lit[y * w..]) {
                    *o = ycocg(c);
                }
            });
            let (ycc, hist, g, pvp) = (&self.ycc, &self.hist, &self.g, self.prev_vp);
            par_rows(&mut self.hist_next, w, |y, row| {
                let r = |yy: usize| &ycc[yy * w..(yy + 1) * w];
                let rows = [r(y.saturating_sub(1)), r(y), r((y + 1).min(h - 1))];
                for (x, o) in row.iter_mut().enumerate() {
                    *o = taa(lit, rows, hist, g, &pvp, jitter, w, h, x, y);
                }
            });
            std::mem::swap(&mut self.hist, &mut self.hist_next);
        } else {
            self.hist.copy_from_slice(&self.lit);
        }
        self.hist_valid = true;
        self.prev_vp = vp;
        self.times.taa = ms(t0);

        // 6. particles, bloom, tonemap
        let t0 = Instant::now();
        self.hdr.copy_from_slice(&self.hist);
        if !self.fires.is_empty() {
            self.draw_fires(scene, &fe);
        }
        self.step_particles(scene, &fe, t, dt);
        self.draw_particles(scene, &vp);
        if cfg.motion_blur > 0.0 && self.hist_valid {
            motion_blur(&self.hdr, &mut self.hist_next, &self.vel, &self.g.depth, w, h, cfg.motion_blur, self.frame);
            std::mem::swap(&mut self.hdr, &mut self.hist_next);
        }
        if scene.camera.aperture > 0.0 {
            let focus = scene.camera.focus.unwrap_or_else(|| (fe.target - fe.eye).len()).max(0.01);
            let radius = scene.camera.aperture * h as f32 / 100.0;
            let cocs = &mut self.post_scratch.cocs;
            dof(&self.hdr, &mut self.hist_next, &self.g.depth, w, h, focus, radius, self.pixel_aspect, cocs);
            // hist_next is free scratch here: TAA refills it next frame
            std::mem::swap(&mut self.hdr, &mut self.hist_next);
        }
        let exposure = cfg.exposure;
        if exposure != 1.0 {
            par_rows(&mut self.hdr, w, |_, row| row.iter_mut().for_each(|c| *c *= exposure));
        }
        if cfg.streaks > 0.0 || cfg.flare > 0.0 {
            lens(&mut self.hdr, w, h, cfg.streaks, cfg.flare, cfg.bloom_threshold);
        }
        if cfg.bloom > 0.0 {
            bloom(&mut self.hdr, w, h, cfg.bloom, cfg.bloom_threshold, &mut self.post_scratch);
        }
        grade(&self.hdr, &mut self.out, w, h, cfg, self.pixel_aspect, self.frame);
        self.times.post = ms(t0);
        self.shadow_maps = shadows;
        self.fe = fe;
        self.frame = self.frame.wrapping_add(1);
    }

    /// Advance each fire's solver, then hand its light to the lighting:
    /// - three soft point lights at the left, middle and right thirds of the flames, short-ranged (they have
    ///   no shadow map, so they must not reach past the firebox walls), lighting the firebox and hearth;
    /// - one spot just in front of the open side (+z of the box), aimed into the room with a cone narrower
    ///   than a half space, carrying the whole fire's light: everything behind the opening's plane (the wall
    ///   around the fireplace, the back of the surround) lies outside its cone, so nothing leaks through the
    ///   walls without a shadow map, and the room gets the fan of light a real opening throws.
    fn step_fires(&mut self, scene: &Scene, fe: &mut FrameEval, t: f32, dt: f32) {
        use crate::fire::FireSim;
        self.fires.truncate(scene.fires.len());
        for (k, fc) in scene.fires.iter().enumerate() {
            match self.fires.get(k) {
                Some(f) if f.fits(fc) => {}
                Some(_) => self.fires[k] = FireSim::new(fc, t),
                None => self.fires.push(FireSim::new(fc, t)),
            }
            let origin = fc.pos.at(t, V3::ZERO);
            let sim = &mut self.fires[k];
            sim.advance(fc, dt, origin);
            if fc.light <= 0.0 {
                continue;
            }
            let reach = fc.size.x.max(fc.size.y) * 0.85;
            let mut total = V3::ZERO;
            for l in sim.lights {
                total += l.radiance;
                if l.radiance.max_c() <= 0.0 {
                    continue;
                }
                fe.lights.push(LightF {
                    kind: LightKind::Point,
                    pos: l.pos,
                    dir: V3::ZERO,
                    radiance: l.radiance * FIRE_LIGHT,
                    range: reach,
                    soft: 0.12,
                    right: V3::ZERO,
                    up: V3::ZERO,
                    half: (0.0, 0.0),
                    shadow: false,
                    cos_cone: -1.0,
                });
            }
            if total.max_c() > 0.0 {
                fe.lights.push(LightF {
                    kind: LightKind::Spot,
                    pos: origin + v3(0.0, fc.size.y * 0.3, fc.size.z * 0.5 + 0.05),
                    dir: v3(0.0, -0.25, 1.0).norm(),
                    radiance: total * FIRE_ROOM_LIGHT,
                    range: 14.0,
                    soft: 0.6,
                    right: V3::ZERO,
                    up: V3::ZERO,
                    half: (0.0, 0.0),
                    shadow: false,
                    cos_cone: 0.17,
                });
            }
        }
    }

    /// Composite the fires over the anti-aliased frame (after TAA: flames change too fast for history, and
    /// the volume is smooth enough to need none). Each pixel marches its ray through the box of the cells
    /// that hold anything, up to the surface it sees, adding emission and dimming by soot. Hot air bends the
    /// light behind it: the background is fetched from a shimmering offset scaled by the heat along the ray.
    fn draw_fires(&mut self, scene: &Scene, fe: &FrameEval) {
        let (w, h) = (self.w, self.h);
        let basis = cam_basis(scene, fe, w as f32 / (h as f32 * self.pixel_aspect));
        let eye = fe.eye;
        for (fc, sim) in scene.fires.iter().zip(&self.fires) {
            let origin = fc.pos.at(fe.t, V3::ZERO);
            let Some((blo, bhi)) = sim.active_box(fc, origin) else { continue };
            let base = origin - v3(fc.size.x * 0.5, 0.0, fc.size.z * 0.5);
            let inv_cell = 1.0 / sim.cell;
            let step = sim.cell * 0.6;
            let (haze, time) = (fc.haze * w as f32 / 80.0, sim.time);
            let (g, hist) = (&self.g, &self.hist);
            par_rows(&mut self.hdr, w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let nx = ((x as f32 + 0.5) / w as f32) * 2.0 - 1.0;
                    let ny = 1.0 - ((y as f32 + 0.5) / h as f32) * 2.0;
                    let rd = (basis.fwd + basis.rx * nx + basis.uy * ny).norm();
                    let Some((t0, t1)) = ray_box(eye, rd, blo, bhi) else { continue };
                    let i = y * w + x;
                    let t1 = if g.mat[i] == BG { t1 } else { t1.min((g.pos[i] - eye).len()) };
                    if t1 <= t0 {
                        continue;
                    }
                    let (mut col, mut trans, mut heat) = (V3::ZERO, 1.0f32, 0.0f32);
                    let mut tt = t0 + step * crate::fire::ign(x, y);
                    while tt < t1 {
                        let gp = (eye + rd * tt - base) * inv_cell - V3::splat(0.5);
                        let l = sim.look_at(gp);
                        col += v3(l[0], l[1], l[2]) * (trans * step);
                        trans *= (-l[3] * step).exp();
                        heat += l[4] * step;
                        if trans < 0.01 {
                            break;
                        }
                        tt += step;
                    }
                    let behind = if haze > 0.0 && heat > 1e-3 {
                        let (fx, fy) = (x as f32, y as f32);
                        let wob = (fy * 0.8 - time * 11.0 + fx * 0.21).sin() + 0.5 * (fy * 1.7 + time * 7.0).sin();
                        let k = haze * heat * wob;
                        sample_bilinear(hist, w, h, fx + 0.5 + k, fy + 0.5 + 0.3 * k)
                    } else {
                        *o
                    };
                    *o = behind * trans + col;
                }
            });
        }
    }

    fn step_particles(&mut self, scene: &Scene, fe: &FrameEval, t: f32, dt: f32) {
        if self.emit_acc.len() != scene.particles.len() {
            self.emit_acc = vec![0.0; scene.particles.len()];
            // steady-state population is rate x lifetime (lifetimes go up to 1.4x `life`): reserve it once so
            // the particle list never reallocates mid-animation
            let cap: f32 = scene.particles.iter().map(|c| c.rate * c.life * 1.4 + 2.0).sum();
            self.particles.reserve((cap.ceil() as usize).min(1 << 16));
        }
        let dt = dt.clamp(0.0, 0.1);
        for p in self.particles.iter_mut() {
            let c = &scene.particles[p.cfg];
            let s = p.seed;
            let wob = v3(noise1(t * 1.3, s ^ 1), noise1(t * 1.1, s ^ 2) * 0.3, noise1(t * 1.2, s ^ 3)) * 0.08;
            p.v += (c.gravity + wob) * dt;
            p.v *= (-c.drag * dt).exp();
            p.p += p.v * dt;
            p.age += dt;
        }
        self.particles.retain(|p| p.age < p.life);
        for (ci, c) in scene.particles.iter().enumerate() {
            self.emit_acc[ci] += c.rate * dt;
            while self.emit_acc[ci] >= 1.0 {
                self.emit_acc[ci] -= 1.0;
                let origin = match &c.emitter {
                    Emitter::Point(p) => *p,
                    Emitter::Node(i) => fe.world[*i].point(scene.geos[scene.nodes[*i].geo].center),
                    Emitter::Box(cen, half) => {
                        *cen + v3(
                            (self.rng.next() * 2.0 - 1.0) * half.x,
                            (self.rng.next() * 2.0 - 1.0) * half.y,
                            (self.rng.next() * 2.0 - 1.0) * half.z,
                        )
                    }
                };
                let jit = self.rng.sphere() * c.spread;
                let vj = self.rng.sphere() * (c.velocity.len() * 0.5);
                let life = c.life * (0.6 + 0.8 * self.rng.next());
                let seed = (self.rng.next() * 1e6) as u32;
                self.particles.push(Particle { p: origin + jit, v: c.velocity + vj, age: 0.0, life, cfg: ci, seed });
            }
        }
    }

    fn draw_particles(&mut self, scene: &Scene, vp: &Mat4) {
        let (w, h) = (self.w, self.h);
        for p in &self.particles {
            let c = &scene.particles[p.cfg];
            let cl = vp.project(p.p);
            if cl[3] <= 1e-3 {
                continue;
            }
            let sx = (cl[0] / cl[3] * 0.5 + 0.5) * w as f32;
            let sy = (0.5 - cl[1] / cl[3] * 0.5) * h as f32;
            let k = (p.age / p.life).clamp(0.0, 1.0);
            let fade = (1.0 - k * k) * smoothstep(0.0, 0.1, k);
            let col = c.c0.lerp(c.c1, k) * fade;
            let sz = c.size as i64;
            if c.stretch > 0.0 {
                // streak: walk from the head back to where the particle was `stretch` seconds ago
                let tail = vp.project(p.p - p.v * c.stretch);
                if tail[3] <= 1e-3 {
                    continue;
                }
                let tx = (tail[0] / tail[3] * 0.5 + 0.5) * w as f32;
                let ty = (0.5 - tail[1] / tail[3] * 0.5) * h as f32;
                let n = ((tx - sx).abs().max((ty - sy).abs()).ceil() as usize).clamp(1, 64);
                for s in 0..=n {
                    let f = s as f32 / n as f32;
                    let (x, y) = ((sx + (tx - sx) * f) as i64, (sy + (ty - sy) * f) as i64);
                    if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                        continue;
                    }
                    let i = y as usize * w + x as usize;
                    let z = cl[3] + (tail[3] - cl[3]) * f;
                    if self.g.depth[i] + 0.01 < z {
                        continue;
                    }
                    self.hdr[i] += col * ((1.0 - f) / (1.0 + n as f32 * 0.15));
                }
                continue;
            }
            for dy in 0..sz {
                for dx in 0..sz {
                    let (x, y) = (sx as i64 + dx, sy as i64 + dy);
                    if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
                        continue;
                    }
                    let i = y as usize * w + x as usize;
                    if self.g.depth[i] + 0.01 < cl[3] {
                        continue;
                    }
                    self.hdr[i] += col;
                }
            }
        }
    }
}

fn ms(t: Instant) -> f32 {
    t.elapsed().as_secs_f32() * 1000.0
}

// ---------- passes ----------

#[allow(clippy::too_many_arguments)]
fn raster_gbuf(
    g: &mut GBuf,
    w: usize,
    h: usize,
    scene: &Scene,
    fe: &FrameEval,
    prev_world: &[Mat4],
    vp: &Mat4,
    jit: (f32, f32),
    glass: bool,
) {
    let near = scene.camera.near;
    // 1. vertex stage: transform, project, clip against the near plane, fan into screen triangles
    let mut tris = std::mem::take(&mut g.tris);
    tris.clear();
    let (mut wp, mut wn, mut wpp, mut poly) = std::mem::take(&mut g.vs);
    for (ni, node) in scene.nodes.iter().enumerate() {
        if !node.visible || (scene.materials[node.material].transmission > 0.0) != glass {
            continue;
        }
        let geo = &scene.geos[node.geo];
        let m = &fe.world[ni];
        wp.clear();
        wn.clear();
        wp.extend(geo.pos.iter().map(|p| m.point(*p)));
        wpp.clear();
        let mp = prev_world.get(ni).unwrap_or(m);
        wpp.extend(geo.pos.iter().map(|p| mp.point(*p)));
        wn.extend(geo.nrm.iter().map(|n| m.normal(*n)));
        let parts = !node.part_mats.is_empty() && geo.part.len() == geo.tri.len();
        for (ti, t) in geo.tri.iter().enumerate() {
            let mat = if parts { node.part_mats[geo.part[ti] as usize] } else { node.material } as u16;
            let uv = |k: usize| geo.uv.get(k).copied().unwrap_or([0.0; 2]);
            let mk = |k: usize| CV { c: vp.project(wp[k]), wp: wp[k], n: wn[k], op: geo.pos[k], uv: uv(k), pp: wpp[k] };
            let tri = [mk(t[0] as usize), mk(t[1] as usize), mk(t[2] as usize)];
            if tri.iter().all(|v| v.c[3] < near) {
                continue;
            }
            let bump = scene.materials[mat as usize].maps.normal.as_ref().and_then(|_| uv_frame(&tri));
            clip_near(tri, near, &mut poly);
            if poly.len() < 3 {
                continue;
            }
            let scr = |v: &CV| {
                let iw = 1.0 / v.c[3];
                ((v.c[0] * iw * 0.5 + 0.5) * w as f32 + jit.0, (0.5 - v.c[1] * iw * 0.5) * h as f32 + jit.1, iw)
            };
            for k in 1..poly.len() - 1 {
                let s = [scr(&poly[0]), scr(&poly[k]), scr(&poly[k + 1])];
                let (x0, x1) = (s[0].0.min(s[1].0).min(s[2].0), s[0].0.max(s[1].0).max(s[2].0));
                let (y0, y1) = (s[0].1.min(s[1].1).min(s[2].1), s[0].1.max(s[1].1).max(s[2].1));
                // off-screen (or NaN) triangles never reach a band
                if !(x1 >= 0.0 && x0 <= w as f32 && y1 >= 0.0 && y0 <= h as f32) {
                    continue;
                }
                let (y0, y1) = (y0.floor().max(0.0) as u32, (y1.ceil() as u32).min(h as u32 - 1));
                tris.push(STri { v: [poly[0], poly[k], poly[k + 1]], s, mat, bump, y0, y1 });
            }
        }
    }
    // 2. bin triangles by row band (in submission order, so equal depths resolve as before)
    let nb = h.div_ceil(BAND);
    g.bins.build(nb, tris.len(), |k| Some((tris[k].y0 as usize / BAND, tris[k].y1 as usize / BAND)));
    // 3. raster, one band per task: depth, triangle id and barycentrics only
    g.tid.resize(w * h, u32::MAX);
    g.bc.resize(w * h, [0.0; 3]);
    {
        let (dp, tp, bp) = (SendPtr(g.depth.as_mut_ptr()), SendPtr(g.tid.as_mut_ptr()), SendPtr(g.bc.as_mut_ptr()));
        let (tris, bins) = (&tris, &g.bins);
        crate::pool::global().run(nb, &|b| {
            let (r0, r1) = (b * BAND, ((b + 1) * BAND).min(h));
            let (s, n) = (r0 * w, (r1 - r0) * w);
            // SAFETY: bands cover disjoint row ranges; the buffers are not otherwise touched until `run` returns.
            let (depth, tid, bc) = unsafe {
                (
                    std::slice::from_raw_parts_mut(dp.get().add(s), n),
                    std::slice::from_raw_parts_mut(tp.get().add(s), n),
                    std::slice::from_raw_parts_mut(bp.get().add(s), n),
                )
            };
            depth.fill(f32::INFINITY);
            tid.fill(u32::MAX);
            for &ti in bins.band(b) {
                raster_rows(w, r0, r1, tris[ti as usize].s, |x, y, q, z| {
                    let i = (y - r0) * w + x;
                    if z < depth[i] {
                        depth[i] = z;
                        tid[i] = ti;
                        bc[i] = q;
                    }
                });
            }
        });
    }
    // 4. resolve: interpolate attributes once per visible pixel (no overdraw cost, one normal-map fetch)
    {
        let ptrs = (
            SendPtr(g.pos.as_mut_ptr()),
            SendPtr(g.prev.as_mut_ptr()),
            SendPtr(g.nrm.as_mut_ptr()),
            SendPtr(g.opos.as_mut_ptr()),
            SendPtr(g.uv.as_mut_ptr()),
        );
        let (tris, tid, bc) = (&tris, &g.tid, &g.bc);
        par_rows(&mut g.mat, w, |y, mrow| {
            for (x, mo) in mrow.iter_mut().enumerate() {
                let i = y * w + x;
                let t = tid[i];
                if t == u32::MAX {
                    *mo = BG;
                    continue;
                }
                let t = &tris[t as usize];
                let [l0, l1, l2] = bc[i];
                let [a, b, c] = &t.v;
                let n = (a.n * l0 + b.n * l1 + c.n * l2).norm();
                let uv = [a.uv[0] * l0 + b.uv[0] * l1 + c.uv[0] * l2, a.uv[1] * l0 + b.uv[1] * l1 + c.uv[1] * l2];
                let nrm = match t.bump {
                    Some((tan, up)) => {
                        let maps = &scene.materials[t.mat as usize].maps;
                        match maps.normal.as_deref() {
                            Some(tex) => bump_normal(n, tan, up, tex.sample(uv[0], uv[1]), maps.normal_scale),
                            None => n,
                        }
                    }
                    None => n,
                };
                // SAFETY: pixel `i` belongs to this row only; `par_rows` hands out disjoint rows.
                unsafe {
                    *ptrs.0.get().add(i) = a.wp * l0 + b.wp * l1 + c.wp * l2;
                    *ptrs.1.get().add(i) = a.pp * l0 + b.pp * l1 + c.pp * l2;
                    *ptrs.2.get().add(i) = nrm;
                    *ptrs.3.get().add(i) = a.op * l0 + b.op * l1 + c.op * l2;
                    *ptrs.4.get().add(i) = uv;
                }
                *mo = t.mat;
            }
        });
    }
    g.tris = tris;
    g.vs = (wp, wn, wpp, poly);
}

/// World-space directions of +u and of the image's "up" (-v) across a triangle, for tangent-space normal
/// maps; `None` for degenerate UVs.
fn uv_frame(t: &[CV; 3]) -> Option<(V3, V3)> {
    let (e1, e2) = (t[1].wp - t[0].wp, t[2].wp - t[0].wp);
    let (du1, dv1, du2, dv2) =
        (t[1].uv[0] - t[0].uv[0], t[1].uv[1] - t[0].uv[1], t[2].uv[0] - t[0].uv[0], t[2].uv[1] - t[0].uv[1]);
    let r = du1 * dv2 - du2 * dv1;
    if r.abs() < 1e-12 {
        return None;
    }
    let dpdu = (e1 * dv2 - e2 * dv1) * (1.0 / r);
    let dpdv = (e2 * du1 - e1 * du2) * (1.0 / r);
    (dpdu.len() > 1e-12 && dpdv.len() > 1e-12).then(|| (dpdu, dpdv * -1.0))
}

/// Perturb the interpolated normal `n` by a tangent-space normal-map texel (0..1 per channel), with the
/// frame Gram-Schmidt-orthogonalised against `n` at this pixel.
pub(crate) fn bump_normal(n: V3, tan: V3, up: V3, texel: V3, scale: f32) -> V3 {
    let t = tan - n * n.dot(tan);
    if t.dot(t) < 1e-12 {
        return n; // tangent along the normal (a sliver): no usable frame
    }
    let t = t.norm();
    let b = up - n * n.dot(up) - t * t.dot(up);
    if b.dot(b) < 1e-12 {
        return n;
    }
    let b = b.norm();
    let m = texel * 2.0 - V3::splat(1.0);
    let p = t * (m.x * scale) + b * (m.y * scale) + n * m.z.max(0.0);
    if p.dot(p) > 1e-12 && p.x.is_finite() {
        p.norm()
    } else {
        n
    }
}

/// Buffers the shadow pass reuses from frame to frame.
#[derive(Default)]
struct ShadowScratch {
    pts: Vec<(f32, f32, f32)>,
    tris: Vec<[(f32, f32, f32); 3]>,
    bins: Bins,
}

/// Buffers the post passes reuse from frame to frame.
#[derive(Default)]
struct PostScratch {
    cocs: Vec<f32>,
    blur: Vec<V3>,
    levels: Vec<(Vec<V3>, usize, usize)>,
    sum: Vec<V3>,
}

fn build_shadow(scene: &Scene, fe: &FrameEval, dir: V3, old: Option<ShadowMap>, sc: &mut ShadowScratch) -> ShadowMap {
    // bounding sphere of shadow casters
    let (mut lo, mut hi) = (V3::splat(f32::MAX), V3::splat(f32::MIN));
    for (i, n) in scene.nodes.iter().enumerate() {
        if !n.visible || !n.cast_shadow {
            continue;
        }
        let g = &scene.geos[n.geo];
        let c = fe.world[i].point(g.center);
        let r = g.radius * fe.world[i].max_scale();
        lo = lo.min(c - V3::splat(r));
        hi = hi.max(c + V3::splat(r));
    }
    if lo.x > hi.x {
        lo = V3::splat(-1.0);
        hi = V3::splat(1.0);
    }
    let c = (lo + hi) * 0.5;
    let r = ((hi - lo) * 0.5).len().max(0.01);
    let hint = if dir.y.abs() > 0.95 { v3(0.0, 0.0, 1.0) } else { V3::Y };
    let view = Mat4::look_at(c - dir * (r * 2.0), c, hint);
    let proj = Mat4::ortho(-r, r, -r, r, 0.01, r * 4.0);
    let vp = proj.mul(&view);
    let s = SHADOW_SIZE;
    // vertex stage, then caster triangles binned into row bands rasterised in parallel (a depth minimum does
    // not depend on triangle order)
    let (tris, pts) = (&mut sc.tris, &mut sc.pts);
    tris.clear();
    for (ni, node) in scene.nodes.iter().enumerate() {
        if !node.visible || !node.cast_shadow {
            continue;
        }
        let geo = &scene.geos[node.geo];
        let m = &fe.world[ni];
        pts.clear();
        pts.extend(geo.pos.iter().map(|p| {
            let wp = m.point(*p);
            let cl = vp.project(wp);
            let d = -view.point(wp).z;
            ((cl[0] * 0.5 + 0.5) * s as f32, (0.5 - cl[1] * 0.5) * s as f32, d)
        }));
        tris.extend(geo.tri.iter().map(|t| [pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]]));
    }
    const SB: usize = 16;
    let nb = s / SB;
    sc.bins.build(nb, tris.len(), |k| {
        let t = &tris[k];
        let (y0, y1) = (t[0].1.min(t[1].1).min(t[2].1), t[0].1.max(t[1].1).max(t[2].1));
        (y1 >= 0.0 && y0 < s as f32)
            .then(|| ((y0.max(0.0) as usize / SB).min(nb - 1), (y1.min(s as f32 - 1.0) as usize / SB).min(nb - 1)))
    });
    let bins = &sc.bins;
    // the previous map's buffer is recycled; every band clears its own rows below
    let mut depth = old.map(|o| o.depth).filter(|d| d.len() == s * s).unwrap_or_else(|| vec![0.0; s * s]);
    {
        let dp = SendPtr(depth.as_mut_ptr());
        let tris = &*tris;
        crate::pool::global().run(nb, &|b| {
            let r0 = b * SB;
            // SAFETY: each band owns rows r0..r0+SB of `depth`; nothing else touches it until `run` returns.
            let band = unsafe { std::slice::from_raw_parts_mut(dp.get().add(r0 * s), SB * s) };
            band.fill(f32::INFINITY);
            for &k in bins.band(b) {
                let [a, bb, cc] = tris[k as usize];
                raster_rows(s, r0, r0 + SB, [(a.0, a.1, 1.0), (bb.0, bb.1, 1.0), (cc.0, cc.1, 1.0)], |x, y, bc, _| {
                    let d = a.2 * bc[0] + bb.2 * bc[1] + cc.2 * bc[2];
                    let i = (y - r0) * s + x;
                    if d < band[i] {
                        band[i] = d;
                    }
                });
            }
        });
    }
    let (m, v, hs) = (&vp.m, &view.m, s as f32 * 0.5);
    let rows = [
        (v3(m[0], m[4], m[8]) * hs, (m[12] + 1.0) * hs),
        (v3(m[1], m[5], m[9]) * -hs, (1.0 - m[13]) * hs),
        (v3(-v[2], -v[6], -v[10]), -v[14]),
    ];
    ShadowMap { depth, texel: 2.0 * r / s as f32, rows }
}

fn shadow_lookup(sm: &ShadowMap, p: V3, n: V3, rot: f32) -> f32 {
    let (sx, sy, d) = sm.map(p + n * (sm.texel * 1.5));
    let bias = sm.texel * 1.5;
    let (sn, cs) = sincos(rot);
    let mut lit = 0.0;
    const TAPS: [(f32, f32); 4] = [(0.7, 0.3), (-0.3, 0.7), (-0.7, -0.3), (0.3, -0.7)];
    for (ox, oy) in TAPS {
        let (rx, ry) = ((ox * cs - oy * sn) * 1.6, (ox * sn + oy * cs) * 1.6);
        let (x, y) = ((sx + rx) as i64, (sy + ry) as i64);
        if x < 0 || y < 0 || x >= SHADOW_SIZE as i64 || y >= SHADOW_SIZE as i64 {
            lit += 1.0;
            continue;
        }
        if sm.depth[y as usize * SHADOW_SIZE + x as usize] >= d - bias {
            lit += 1.0;
        }
    }
    lit * 0.25
}

/// Screen-space contact shadow: march a short ray toward the light through the depth buffer.
/// Catches the small occluders (crevices, feet on the floor) that a 512² shadow map blurs away.
/// Returns light visibility in [0, 1]; a hit fades out with distance along the ray.
#[allow(clippy::too_many_arguments)]
fn contact_shadow(g: &GBuf, vp: &Mat4, w: usize, h: usize, p: V3, ldir: V3, len: f32, jitter: f32) -> f32 {
    const STEPS: usize = 8;
    let thick = len * 0.5;
    // projection is linear in homogeneous coordinates: step the clip position instead of re-projecting
    let ray = ClipRay::new(vp, p, ldir * len);
    for k in 1..=STEPS {
        let t = (k as f32 - jitter) / STEPS as f32;
        let Some((sx, sy, sw)) = ray.at(t, w, h) else { return 1.0 };
        if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
            return 1.0;
        }
        let q = sy as usize * w + sx as usize;
        if g.mat[q] == BG {
            continue;
        }
        let dz = sw - g.depth[q];
        // bias grows with depth: one pixel spans more depth far away and on grazing surfaces
        if dz > len * 0.05 + sw * 0.015 && dz < thick {
            return t * t;
        }
    }
    1.0
}

/// A world-space segment `o + d t` in clip space: `vp (o + d t) = c0 + dc t`, so a march needs one reciprocal
/// per step instead of a 4x4 transform.
struct ClipRay {
    c0: [f32; 4],
    dc: [f32; 4],
}

impl ClipRay {
    #[inline]
    fn new(vp: &Mat4, o: V3, d: V3) -> ClipRay {
        let c0 = vp.project(o);
        let m = &vp.m;
        let dc = [
            m[0] * d.x + m[4] * d.y + m[8] * d.z,
            m[1] * d.x + m[5] * d.y + m[9] * d.z,
            m[2] * d.x + m[6] * d.y + m[10] * d.z,
            m[3] * d.x + m[7] * d.y + m[11] * d.z,
        ];
        ClipRay { c0, dc }
    }

    /// Screen position and view depth at `t`, like [`to_screen`] of the point.
    #[inline]
    fn at(&self, t: f32, w: usize, h: usize) -> Option<(f32, f32, f32)> {
        let cw = self.c0[3] + self.dc[3] * t;
        if cw <= 1e-4 {
            return None;
        }
        let iw = 1.0 / cw;
        let (cx, cy) = (self.c0[0] + self.dc[0] * t, self.c0[1] + self.dc[1] * t);
        Some(((cx * iw * 0.5 + 0.5) * w as f32, (0.5 - cy * iw * 0.5) * h as f32, cw))
    }
}

#[inline]
fn to_screen(vp: &Mat4, p: V3, w: usize, h: usize) -> Option<(f32, f32, f32)> {
    let c = vp.project(p);
    if c[3] <= 1e-4 {
        return None;
    }
    Some(((c[0] / c[3] * 0.5 + 0.5) * w as f32, (0.5 - c[1] / c[3] * 0.5) * h as f32, c[3]))
}

#[allow(clippy::too_many_arguments)]
fn ao_gi(
    g: &GBuf,
    hist: &[V3],
    gi_on: bool,
    vp: &Mat4,
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    radius: f32,
    frame: u32,
    samples: usize,
) -> (f32, V3) {
    let i = y * w + x;
    if g.mat[i] == BG {
        return (1.0, V3::ZERO);
    }
    let (p, n) = (g.pos[i], g.nrm[i]);
    let mut rng = Rng(hash2(i as u32, frame.wrapping_mul(9781)));
    let mut occ = 0.0;
    let mut gi = V3::ZERO;
    for _ in 0..samples {
        let d = cosine_dir(n, rng.next(), rng.next());
        let r3 = rng.next();
        let len = radius * (0.1 + 0.9 * r3 * r3);
        let s = p + d * len;
        let Some((sx, sy, sw)) = to_screen(vp, s, w, h) else { continue };
        if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
            continue;
        }
        let q = sy as usize * w + sx as usize;
        let zq = g.depth[q];
        if zq < sw - radius * 0.02 && sw - zq < radius * 2.0 {
            occ += 1.0;
            if gi_on && g.mat[q] != BG {
                let dv = g.pos[q] - p;
                let dn = dv.norm();
                let wgt = n.dot(dn).max(0.0) * (-g.nrm[q].dot(dn)).max(0.0);
                let c = hist[q];
                let lum = c.luma();
                let c = if lum > 8.0 { c * (8.0 / lum) } else { c };
                gi += c * wgt;
            }
        }
    }
    (1.0 - occ / samples as f32, gi * (2.0 / samples as f32))
}

/// Screen-space reflection: march the (roughness-jittered) mirror ray through the depth buffer and fetch
/// the hit from last frame's history. Returns (colour, confidence); the shader blends it over the sky term.
/// Jittered rays on rough surfaces average out under TAA into a blurry reflection.
#[allow(clippy::too_many_arguments)]
fn ssr(
    scene: &Scene,
    g: &GBuf,
    hist: &[V3],
    vp: &Mat4,
    pvp: &Mat4,
    eye: V3,
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    frame: u32,
) -> (V3, f32) {
    let i = y * w + x;
    if g.mat[i] == BG {
        return (V3::ZERO, 0.0);
    }
    let m = &scene.materials[g.mat[i] as usize];
    let rough = surface(m, g.opos[i], g.uv[i], 0.0, &[]).rough;
    if rough > 0.6 {
        return (V3::ZERO, 0.0);
    }
    let p = g.pos[i];
    let v = (eye - p).norm();
    let mut n = g.nrm[i];
    if n.dot(v) < 0.0 {
        n = -n;
    }
    let mut rng = Rng(hash2(i as u32 ^ 0x5bd1_e995, frame.wrapping_mul(7919)));
    // microfacet-ish jitter: tilt the normal toward a random cosine direction by rough^2
    let a = rough * rough;
    let nj = n.lerp(cosine_dir(n, rng.next(), rng.next()), a.min(1.0)).norm();
    let mut r = (-v).reflect(nj);
    if r.dot(n) <= 0.02 {
        r = (-v).reflect(n);
    }
    let maxd = scene.render.ssr_dist.max(0.05);
    let ray = ClipRay::new(vp, p, r);
    const STEPS: usize = 20;
    let j = rng.next();
    let mut prev_t = 0.0f32;
    for k in 0..STEPS {
        // quadratic spacing: fine near the surface, coarse far away
        let f = (k as f32 + j) / STEPS as f32;
        let t = maxd * (0.004 + f * f);
        let Some((sx, sy, sw)) = ray.at(t, w, h) else { return (V3::ZERO, 0.0) };
        if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
            return (V3::ZERO, 0.0);
        }
        let q = sy as usize * w + sx as usize;
        let zq = g.depth[q];
        let thick = (t - prev_t) * 1.5 + 0.03;
        if zq.is_finite() && sw > zq && sw - zq < thick && q != i {
            // refine between prev_t and t
            let (mut lo, mut hi) = (prev_t, t);
            let mut hit = q;
            for _ in 0..4 {
                let mid = (lo + hi) * 0.5;
                let Some((mx, my, mw)) = ray.at(mid, w, h) else { break };
                let mq = (my.clamp(0.0, h as f32 - 1.0) as usize) * w + mx.clamp(0.0, w as f32 - 1.0) as usize;
                if g.depth[mq].is_finite() && mw > g.depth[mq] {
                    hi = mid;
                    hit = mq;
                } else {
                    lo = mid;
                }
            }
            if g.mat[hit] == BG || g.nrm[hit].dot(r) > 0.3 {
                return (V3::ZERO, 0.0);
            }
            // the hit lives in last frame's image: reproject its position
            let Some((hx, hy, _)) = to_screen(pvp, g.pos[hit], w, h) else { return (V3::ZERO, 0.0) };
            if hx < 0.0 || hy < 0.0 || hx >= w as f32 || hy >= h as f32 {
                return (V3::ZERO, 0.0);
            }
            let c = hist[hy as usize * w + hx as usize];
            let lum = c.luma();
            let c = if lum > 16.0 { c * (16.0 / lum) } else { c };
            // fade near screen edges, at the end of the ray and on rougher surfaces
            let edge = (sx.min(w as f32 - sx) / (w as f32 * 0.08)).min(sy.min(h as f32 - sy) / (h as f32 * 0.08));
            let conf =
                edge.clamp(0.0, 1.0) * (1.0 - smoothstep(0.6, 1.0, hi / maxd)) * (1.0 - smoothstep(0.3, 0.6, rough));
            return (c, conf);
        }
        prev_t = t;
    }
    (V3::ZERO, 0.0)
}

struct Surf {
    base: V3,
    metal: f32,
    rough: f32,
    emit: V3,
    /// light that comes through the water surface (caustics): dimmed by the sun's shadow (30% stays: scattered light)
    sunlit: V3,
    /// emissive texture multiplier (1 without one)
    emit_map: V3,
}

/// `caus` is the material's baked caustic period (see `CAUSTIC_N`), or empty to evaluate the pattern directly.
fn surface(m: &Material, op: V3, uv: [f32; 2], t: f32, caus: &[f32]) -> Surf {
    let mut s = Surf {
        base: m.base,
        metal: m.metallic,
        rough: m.roughness,
        emit: V3::ZERO,
        sunlit: V3::ZERO,
        emit_map: V3::ONE,
    };
    // glTF textures (v runs down the image, as in glTF)
    if let Some(tex) = &m.maps.base {
        s.base = s.base * tex.sample(uv[0], uv[1]);
    }
    if let Some(tex) = &m.maps.mr {
        let mr = tex.sample(uv[0], uv[1]);
        s.rough = (s.rough * mr.y).max(0.02);
        s.metal *= mr.z;
    }
    if let Some(tex) = &m.maps.emissive {
        s.emit_map = tex.sample(uv[0], uv[1]);
    }
    let comp = |a: usize| [op.x, op.y, op.z][a];
    match &m.pattern {
        Pattern::None => {}
        Pattern::Checker(sc) => {
            let k = (op.x / sc).floor() as i64 + (op.y / sc).floor() as i64 + (op.z / sc).floor() as i64;
            if k & 1 == 1 {
                s.base *= 0.35;
            }
        }
        Pattern::Stripes { scale, axis } => {
            if (comp(*axis) / scale * 2.0 * PI).sin() > 0.0 {
                s.base *= 0.5;
            }
        }
        Pattern::Noise { scale, amount } => {
            let n = noise3(op / *scale) * 2.0 - 1.0;
            s.base *= (1.0 + amount * n).max(0.0);
        }
        Pattern::Diamonds { scale, color2 } => {
            let u = op.y / scale;
            let v = op.z.atan2(op.x) * (op.x * op.x + op.z * op.z).sqrt() / scale;
            let (fu, fv) = (u - u.floor(), v - v.floor());
            let dd = (fu - 0.5).abs() + (fv - 0.5).abs();
            let k = 1.0 - smoothstep(0.26, 0.34, dd);
            s.base = s.base.lerp(*color2, k);
            s.rough *= 1.0 - 0.4 * k;
        }
        Pattern::Image { tex, axis, scale } => {
            let (u, v) = match axis {
                0 => (op.z, op.y),
                1 => (op.x, op.z),
                _ => (op.x, op.y),
            };
            s.base = s.base * tex.sample(u / scale, -v / scale);
        }
        Pattern::Bands { axis, scale, color2, turb } => {
            let coord = if *axis == 3 { (op.x * op.x + op.z * op.z).sqrt() } else { comp(*axis) };
            let u = coord / scale + turb * (noise3(op / (scale * 1.7)) - 0.5) * 2.0;
            let f = 0.6 * (0.5 + 0.5 * (u * 2.0 * PI).sin()) + 0.4 * (0.5 + 0.5 * (u * 5.3 + 1.3).sin());
            s.base = s.base.lerp(*color2, f);
        }
        Pattern::Curtain { scale, speed, height } => {
            let (u, h, ts) = (op.x / scale, (op.z / height).clamp(0.0, 1.0), t * speed);
            // fine rays drifting sideways, slow folds brightening and dimming, a sharp lower edge fading upward
            let rays = noise3(v3(u * 6.0 + ts * 0.7, ts * 0.3, 0.5));
            let folds = noise3(v3(u * 0.8 - ts * 0.2, 3.7, ts * 0.1));
            let fade = smoothstep(0.0, 0.05, h) * (-3.0 * h).exp() * (1.0 - h) * (1.0 - h);
            let k = fade * (0.25 + 1.5 * rays * rays) * (0.3 + 1.4 * folds);
            s.emit_map *= k;
        }
        Pattern::Embers { scale, speed, color } => {
            let q = op / *scale;
            // ridges of value noise make a web of thin cracks; a slower field breathes their glow
            let n = noise3(q + v3(0.0, t * speed * 0.2, 0.0));
            let crack = smoothstep(0.9, 0.985, 1.0 - (2.0 * n - 1.0).abs());
            let pulse = 0.35 + 0.65 * noise3(q * 0.37 + v3(t * speed, 0.0, t * speed * 0.7));
            s.emit += *color * (crack * pulse);
            s.base *= 1.0 - 0.6 * crack;
        }
        Pattern::Caustics { scale, speed, color } => {
            let (u, v) = (op.x / scale, op.z / scale);
            let k =
                if caus.len() == CAUSTIC_N * CAUSTIC_N { caustic_tab(caus, u, v) } else { caustic(u, v, t * speed) };
            s.sunlit += *color * k;
        }
        Pattern::Spots { scale, cover, color2 } => {
            let n = noise3(op / *scale) * 0.7 + noise3(op / (*scale * 0.35)) * 0.3;
            let th = 1.0 - cover.clamp(0.0, 1.0);
            s.base = s.base.lerp(*color2, smoothstep(th - 0.03, th + 0.03, n));
        }
        Pattern::Puddles { scale, cover } => {
            let n = noise3(op / *scale) * 0.75 + noise3(op / (*scale * 0.3)) * 0.25;
            let th = 1.0 - cover.clamp(0.0, 1.0);
            let k = smoothstep(th - 0.04, th + 0.04, n);
            s.rough += (0.03 - s.rough) * k;
            s.base *= 1.0 - 0.6 * k;
        }
        Pattern::Bricks { w, h, mortar } => {
            let row = (op.y / h).floor();
            // along x + z, so the courses wrap around a corner: a face looking along x still gets head joints
            let u = (op.x + op.z) / w + 0.5 * (row as i64 & 1) as f32;
            let col = u.floor();
            let (fu, fv) = ((u - col) * w, (op.y / h - row) * h);
            let edge = fu.min(w - fu).min(fv).min(h - fv);
            let m = 1.0 - smoothstep(h * 0.08, h * 0.16, edge);
            // per-brick tint so the wall is not a flat repeat
            let tint = 0.7 + 0.6 * u01(hash2(col as i32 as u32, row as i32 as u32 ^ 0x9e37));
            s.base = (s.base * tint).lerp(*mortar, m);
            s.rough = s.rough + (1.0 - s.rough) * m;
        }
        Pattern::WaveLine { axis, freq, amp, width, color2, offset } => {
            let a = comp(*axis);
            let other = if *axis == 1 { op.x } else { op.y };
            let ph = a * freq * 2.0 * PI;
            let y0 = offset + amp * (ph.sin() + 0.35 * (ph * 2.3 + 1.0).sin());
            let dist = (other - y0).abs();
            let line = 1.0 - smoothstep(width * 0.5, *width, dist);
            let zone = if other < y0 { 0.18 } else { 0.0 };
            let k = line.max(zone);
            s.base = s.base.lerp(*color2, k);
            s.metal += (0.1 - s.metal) * k;
            s.rough += (0.45 - s.rough) * k;
        }
    }
    s
}

/// acos to within 7e-5 rad (Abramowitz & Stegun 4.4.45): a square root and a cubic instead of a libm call.
#[inline]
fn acos_fast(x: f32) -> f32 {
    let a = x.abs().min(1.0);
    let r = (1.0 - a).sqrt() * (1.570_728_8 + a * (-0.212_114_4 + a * (0.074_261 + a * -0.018_729_3)));
    if x < 0.0 {
        PI - r
    } else {
        r
    }
}

#[inline]
fn fresnel(f0: V3, c: f32) -> V3 {
    let k = (1.0 - c).clamp(0.0, 1.0).powi(5);
    f0 + (V3::ONE - f0) * k
}

/// GGX specular * NdotL.
#[inline]
fn ggx(n: V3, v: V3, l: V3, rough: f32, f0: V3) -> V3 {
    let nl = n.dot(l);
    if nl <= 0.0 {
        return V3::ZERO;
    }
    // H = v + l is never normalised: |H|^2 = 2 + 2 v.l, n.h = (n.v + n.l) / |H|, v.h = |H| / 2
    let nvr = n.dot(v);
    let nv = nvr.max(1e-4);
    let hh = (2.0 + 2.0 * v.dot(l)).max(1e-8);
    let nh = (nvr + nl).max(0.0);
    let a = rough * rough;
    let a2 = a * a;
    // dd = (n.h)^2 (a2 - 1) + 1 = xx / |H|^2
    let xx = nh * nh * (a2 - 1.0) + hh;
    let k = (rough + 1.0) * (rough + 1.0) * 0.125;
    // D * G / (4 nl nv) * nl with Schlick-Smith G, folded into one division: the nl and nv of G cancel
    // against the 4 nl nv denominator, leaving a2 nl / (4 pi dd^2 (nl(1-k)+k) (nv(1-k)+k))
    let spec = a2 * nl * hh * hh / (4.0 * PI * xx * xx * (nl * (1.0 - k) + k) * (nv * (1.0 - k) + k));
    fresnel(f0, (hh.sqrt() * 0.5).min(1.0)) * spec
}

#[allow(clippy::too_many_arguments)]
fn shade(
    scene: &Scene,
    fe: &FrameEval,
    shadows: &[Option<ShadowMap>],
    g: &GBuf,
    aogi: &[(f32, V3)],
    ssr: &[(V3, f32)],
    caus: &[Vec<f32>],
    vp: &Mat4,
    w: usize,
    h: usize,
    i: usize,
    frame: u32,
) -> V3 {
    let env = &scene.env;
    let cfg = &scene.render;
    if g.mat[i] == BG {
        return env.background;
    }
    let m = &scene.materials[g.mat[i] as usize];
    let p = g.pos[i];
    let v = (fe.eye - p).norm();
    let mut n = g.nrm[i];
    if n.dot(v) < 0.0 {
        n = -n;
    }
    let s = surface(m, g.opos[i], g.uv[i], fe.t, &caus[g.mat[i] as usize]);
    let diff_c = s.base * (1.0 - s.metal);
    let f0 = V3::splat(0.04).lerp(s.base, s.metal);
    let rough = s.rough.max(0.03);
    let rot = u01(hash2(i as u32, frame)) * 2.0 * PI;
    let nv = n.dot(v).max(1e-4);
    let refl = (-v).reflect(n);
    let nvr = n.dot(v); // n faces v, so this is nv before its 1e-4 floor
    let a = rough * rough;

    let mut sun_vis: Option<f32> = None;
    let mut col = V3::ZERO;
    for (li, l) in fe.lights.iter().enumerate() {
        let sh = || match &shadows[li] {
            Some(sm) => {
                let k = shadow_lookup(sm, p, n, rot);
                if k > 0.0 && cfg.contact_shadows > 0.0 {
                    let ldir = if l.kind == LightKind::Directional { -l.dir } else { (l.pos - p).norm() };
                    k * contact_shadow(g, vp, w, h, p + n * 0.01, ldir, cfg.contact_shadows, rot / (2.0 * PI))
                } else {
                    k
                }
            }
            None => 1.0,
        };
        match l.kind {
            LightKind::Directional => {
                let ldir = -l.dir;
                let nl = n.dot(ldir);
                if nl <= 0.0 {
                    continue;
                }
                let k = sh();
                if sun_vis.is_none() && shadows[li].is_some() {
                    sun_vis = Some(k);
                }
                col += (diff_c * (nl / PI) + ggx(n, v, ldir, rough, f0)) * l.radiance * k;
            }
            LightKind::Point | LightKind::Spot => {
                let d = l.pos - p;
                let d2 = d.dot(d);
                if d2 >= l.range * l.range {
                    continue; // outside the light's window: contributes exactly 0
                }
                let rinv = 1.0 / d2.sqrt().max(1e-6);
                let ldir = d * rinv;
                let nl = n.dot(ldir);
                if nl <= 0.0 {
                    continue;
                }
                let x2 = d2 * (1.0 / (l.range * l.range));
                let win = (1.0 - x2 * x2).clamp(0.0, 1.0);
                let mut att = win * win;
                if l.kind == LightKind::Spot {
                    att *= smoothstep(l.cos_cone, l.cos_cone + (1.0 - l.cos_cone) * 0.3, (-ldir).dot(l.dir));
                    att *= sh();
                }
                // GGX with the sphere-light lobe widening of Karis 2013 (alpha' = alpha + soft / 2d, energy
                // renormalised by (alpha / alpha')^2), written out so it costs one division: with H = v + l,
                // |H|^2 = 2 + 2 v.l, n.h = (n.v + n.l) / |H| and v.h = |H| / 2, and the alpha'^2 of D cancels the
                // renormalisation. Spec = nl a^2 |H|^4 / (4 pi X^2 G1 G2) with X = (n.v + n.l)^2 (a'^2 - 1) + |H|^2.
                let aw = (a + l.soft * 0.5 * rinv).min(1.0);
                let hh = (2.0 + 2.0 * v.dot(ldir)).max(1e-8);
                let nh = (nvr + nl).max(0.0);
                let xx = nh * nh * (aw * aw - 1.0) + hh;
                let kr = aw.sqrt() + 1.0;
                let k = kr * kr * 0.125;
                let g = (nl * (1.0 - k) + k) * (nv * (1.0 - k) + k);
                let q = att / ((d2 + l.soft * l.soft + 1e-4) * (4.0 * PI * xx * xx * g));
                let spec = fresnel(f0, (hh.sqrt() * 0.5).min(1.0)) * (nl * a * a * hh * hh);
                // diffuse nl / pi carries the same q once the GGX denominator is multiplied back in
                col += (diff_c * (nl * 4.0 * xx * xx * g) + spec) * (l.radiance * q);
            }
            LightKind::Softbox => {
                let dv = l.pos - p;
                let dl = dv.len();
                let ld = dv * (1.0 / dl.max(1e-6));
                let nl = n.dot(ld);
                let k = sh() * (1.0 - (dl / l.range).powi(4)).clamp(0.0, 1.0).powi(2);
                if nl > 0.0 {
                    col += diff_c * (nl / PI) * l.radiance * k;
                }
                // representative point on the rectangle
                let denom = refl.dot(l.dir);
                let x = if denom < -1e-4 {
                    let t = (l.pos - p).dot(l.dir) / denom;
                    if t > 0.0 {
                        p + refl * t
                    } else {
                        l.pos
                    }
                } else {
                    l.pos
                };
                let loc = x - l.pos;
                let q = l.pos
                    + l.right * loc.dot(l.right).clamp(-l.half.0, l.half.0)
                    + l.up * loc.dot(l.up).clamp(-l.half.1, l.half.1);
                let lq = q - p;
                let dist = lq.len().max(1e-4);
                let ls = lq / dist;
                if n.dot(ls) <= 0.0 {
                    continue;
                }
                // lobe width vs angular size of the strip's short side
                let a = rough * rough;
                let rho = l.half.0.min(l.half.1) / dist;
                let ang = acos_fast(refl.dot(ls));
                let lobe = (a * 1.2).max(0.004);
                let cover = (rho / lobe).min(1.0);
                let hv = (v + ls).norm();
                let f = fresnel(f0, v.dot(hv).max(0.0));
                let spec = f * ((-(ang * ang) / (2.0 * lobe * lobe)).exp() * cover);
                // rough surfaces: fall back to GGX for the broad part
                let broad = ggx(n, v, ls, rough.max(0.2), f0) * (rough * rough);
                col += (spec + broad) * l.radiance * k;
            }
        }
    }

    let (ao, gi) = aogi[i];
    let ao_k = 1.0 - cfg.ao * (1.0 - ao);
    let fr = f0 + (V3::splat((1.0 - rough).max(f0.max_c())) - f0) * (1.0 - nv).powi(5);
    col += diff_c * env.sky(n) * ao_k;
    let (sc, sk) = ssr[i];
    col += fr * (env.sky(refl) * ao_k).lerp(sc, sk * cfg.ssr.min(1.0));
    col += diff_c * gi * cfg.gi;
    col += m.emissive * s.emit_map * fe.strength[g.mat[i] as usize]
        + s.emit
        + s.sunlit * (0.3 + 0.7 * sun_vis.unwrap_or(1.0));

    if env.fog_density > 0.0 {
        let d = (p - fe.eye).len();
        let f = 1.0 - (-env.fog_density * d * d).exp();
        col = col.lerp(env.fog, f);
    }
    col
}

#[inline]
fn ycocg(c: V3) -> V3 {
    v3(c.x * 0.25 + c.y * 0.5 + c.z * 0.25, c.x * 0.5 - c.z * 0.5, -c.x * 0.25 + c.y * 0.5 - c.z * 0.25)
}
#[inline]
fn rgb(c: V3) -> V3 {
    let (y, co, cg) = (c.x, c.y, c.z);
    v3(y + co - cg, y + cg, y - co - cg)
}

fn sample_bilinear(buf: &[V3], w: usize, h: usize, x: f32, y: f32) -> V3 {
    let x = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let a = buf[y0 * w + x0].lerp(buf[y0 * w + x1], fx);
    let b = buf[y1 * w + x0].lerp(buf[y1 * w + x1], fx);
    a.lerp(b, fy)
}

/// `ycc` is `lit` converted to YCoCg once per pixel (the 3x3 box below would otherwise convert each pixel nine
/// times); `rows` are its rows y-1, y, y+1, clamped at the image edge.
#[allow(clippy::too_many_arguments)]
fn taa(
    lit: &[V3],
    rows: [&[V3]; 3],
    hist: &[V3],
    g: &GBuf,
    pvp: &Mat4,
    jit: (f32, f32),
    w: usize,
    h: usize,
    x: usize,
    y: usize,
) -> V3 {
    let i = y * w + x;
    let cur = lit[i];
    let (mut mn, mut mx) = (V3::splat(f32::MAX), V3::splat(f32::MIN));
    let (mut m1, mut m2) = (V3::ZERO, V3::ZERO);
    let xs = [x.saturating_sub(1), x, (x + 1).min(w - 1)];
    for row in rows {
        for &xx in &xs {
            let c = row[xx];
            mn = mn.min(c);
            mx = mx.max(c);
            m1 += c;
            m2 += c * c;
        }
    }
    // variance box (mean +- 1.25 sigma), kept inside the min/max box
    let mean = m1 / 9.0;
    let sigma = (m2 / 9.0 - mean * mean).max(V3::ZERO);
    let sigma = v3(sigma.x.sqrt(), sigma.y.sqrt(), sigma.z.sqrt()) * 1.25;
    let (px, py) = if g.mat[i] == BG {
        (x as f32 + 0.5, y as f32 + 0.5)
    } else {
        match to_screen(pvp, g.prev[i], w, h) {
            // the rasteriser shifted geometry by +jit, so this pixel holds the surface seen at (centre - jit);
            // its reprojection lands at that point's old position, and history must be read at the old position
            // of the pixel centre itself, or the whole image wobbles by the jitter every frame
            Some((sx, sy, _)) => (sx + jit.0, sy + jit.1),
            None => return cur,
        }
    };
    if px < 0.0 || py < 0.0 || px >= w as f32 || py >= h as f32 {
        return cur;
    }
    let hs = sample_bilinear(hist, w, h, px, py);
    let hc = ycocg(hs);
    // widen a little so converged, noise-free history is not over-clamped
    let pad = (mx - mn) * 0.1;
    let lo = (mean - sigma).max(mn) - pad;
    let hi = (mean + sigma).min(mx) + pad;
    // clip toward the box centre (keeps hue) instead of clamping each channel
    let centre = (lo + hi) * 0.5;
    let d = hc - centre;
    let ext = (hi - lo) * 0.5;
    let r = |a: f32, e: f32| if a.abs() > e { e.max(1e-5) / a.abs() } else { 1.0 };
    let k = r(d.x, ext.x).min(r(d.y, ext.y)).min(r(d.z, ext.z));
    let hr = rgb(centre + d * k);
    // faster blend where the history had to move a lot (disocclusion, motion)
    let moved = (hs - hr).len() / (hr.len() + 0.05);
    let alpha = 0.1 + 0.25 * moved.min(1.0);
    hr.lerp(cur, alpha).max(V3::ZERO)
}

fn downsample(src: &[V3], w: usize, h: usize) -> (Vec<V3>, usize, usize) {
    let mut out = Vec::new();
    let (w2, h2) = downsample_into(src, w, h, |c| c, &mut out);
    (out, w2, h2)
}

/// 2x box downsample of `f(src)` into `out`, rows in parallel (`f` lets the bloom threshold ride along).
fn downsample_into(src: &[V3], w: usize, h: usize, f: impl Fn(V3) -> V3 + Sync, out: &mut Vec<V3>) -> (usize, usize) {
    let (w2, h2) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
    out.clear();
    out.resize(w2 * h2, V3::ZERO);
    par_rows(out, w2, |y, row| {
        let (y0, y1) = (y * 2, (y * 2 + 1).min(h - 1));
        for (x, o) in row.iter_mut().enumerate() {
            let (x0, x1) = (x * 2, (x * 2 + 1).min(w - 1));
            *o = (f(src[y0 * w + x0]) + f(src[y0 * w + x1]) + f(src[y1 * w + x0]) + f(src[y1 * w + x1])) * 0.25;
        }
    });
    (w2, h2)
}

/// [1 2 1] x [1 2 1] blur, renormalised at the borders. Separable (the valid taps at a border are a product of
/// the valid x and y taps, so two 1-D passes give exactly the 2-D result), both passes on the pool.
fn blur3(buf: &mut [V3], w: usize, h: usize, tmp: &mut Vec<V3>) {
    tmp.clear();
    tmp.resize(buf.len(), V3::ZERO);
    let src: &[V3] = buf;
    par_rows(tmp, w, |y, row| {
        let r = &src[y * w..(y + 1) * w];
        for (x, o) in row.iter_mut().enumerate() {
            let (mut s, mut wt) = (r[x] * 2.0, 2.0);
            if x > 0 {
                s += r[x - 1];
                wt += 1.0;
            }
            if x + 1 < w {
                s += r[x + 1];
                wt += 1.0;
            }
            *o = s * (1.0 / wt);
        }
    });
    let tmp = &*tmp;
    par_rows(buf, w, |y, row| {
        let c = &tmp[y * w..(y + 1) * w];
        let up = (y > 0).then(|| &tmp[(y - 1) * w..y * w]);
        let dn = (y + 1 < h).then(|| &tmp[(y + 1) * w..(y + 2) * w]);
        let wt = 1.0 / (2.0 + up.is_some() as u8 as f32 + dn.is_some() as u8 as f32);
        for (x, o) in row.iter_mut().enumerate() {
            let mut s = c[x] * 2.0;
            if let Some(u) = up {
                s += u[x];
            }
            if let Some(d) = dn {
                s += d[x];
            }
            *o = s * wt;
        }
    });
}

fn bloom(hdr: &mut [V3], w: usize, h: usize, strength: f32, threshold: f32, sc: &mut PostScratch) {
    // the bright pass rides along with the first downsample: no full-resolution scratch image
    let bright = |c: V3| {
        let l = c.max_c();
        c * ((l - threshold) / (l + 1e-4)).max(0.0)
    };
    // up to 4 levels, their buffers kept in `sc.levels` across frames
    let mut n = 0;
    loop {
        if sc.levels.len() <= n {
            sc.levels.push((Vec::new(), 0, 0));
        }
        let (done, rest) = sc.levels.split_at_mut(n);
        let lv = &mut rest[0];
        let (dw, dh) = match done.last() {
            None => downsample_into(hdr, w, h, bright, &mut lv.0),
            Some((prev, pw, ph)) => downsample_into(prev, *pw, *ph, |c| c, &mut lv.0),
        };
        (lv.1, lv.2) = (dw, dh);
        blur3(&mut lv.0, dw, dh, &mut sc.blur);
        n += 1;
        if dw <= 2 || dh <= 2 || n == 4 {
            break;
        }
    }
    let levels = &sc.levels[..n];
    // sum the levels at the first level's (half) resolution, then one bilinear fetch per full-res pixel:
    // 2.3x fewer fetches than sampling every level per pixel, and the extra smoothing suits a glow
    let k = strength / n as f32 * 2.0;
    let (l0, w0, h0) = (&levels[0].0, levels[0].1, levels[0].2);
    sc.sum.clear();
    sc.sum.resize(w0 * h0, V3::ZERO);
    let rest = &levels[1..];
    par_rows(&mut sc.sum, w0, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut s = l0[y * w0 + x];
            for (buf, lw, lh) in rest {
                let fx = (x as f32 + 0.5) * *lw as f32 / w0 as f32;
                let fy = (y as f32 + 0.5) * *lh as f32 / h0 as f32;
                s += sample_bilinear(buf, *lw, *lh, fx, fy);
            }
            *o = s * k;
        }
    });
    let sum = &sc.sum;
    par_rows(hdr, w, |y, row| {
        let fy = (y as f32 + 0.5) * h0 as f32 / h as f32;
        for (x, o) in row.iter_mut().enumerate() {
            *o += sample_bilinear(sum, w0, h0, (x as f32 + 0.5) * w0 as f32 / w as f32, fy);
        }
    });
}

fn agx(c: V3) -> V3 {
    let c = c.max(V3::splat(1e-10));
    let v = v3(
        0.842479 * c.x + 0.0784336 * c.y + 0.0792237 * c.z,
        0.0423282 * c.x + 0.878469 * c.y + 0.0791661 * c.z,
        0.0423757 * c.x + 0.0784336 * c.y + 0.879143 * c.z,
    );
    let (lo, hi) = (-12.47393f32, 4.026069f32);
    let curve = |x: f32| {
        let x = ((x.max(1e-10).log2()).clamp(lo, hi) - lo) / (hi - lo);
        let x2 = x * x;
        let x4 = x2 * x2;
        15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232
    };
    let v = v.map(curve);
    v3(
        1.19688 * v.x - 0.0980209 * v.y - 0.0990297 * v.z,
        -0.0528969 * v.x + 1.1519 * v.y - 0.0989612 * v.z,
        -0.0529716 * v.x - 0.0980435 * v.y + 1.15107 * v.z,
    )
    .clamp01()
}

fn aces(c: V3) -> V3 {
    c.map(|x| {
        let x = x * 0.6;
        ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
    })
}

fn grade(hdr: &[V3], out: &mut [V3], w: usize, h: usize, cfg: &RenderCfg, pa: f32, frame: u32) {
    let aspect = w as f32 / (h as f32 * pa);
    par_rows(out, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let mut d = if cfg.chroma > 0.0 {
                // lateral chromatic aberration: red sampled outward, blue inward, growing with radius^2
                let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
                let (dx, dy) = ((x as f32 + 0.5 - cx) / cx, (y as f32 + 0.5 - cy) / cy);
                let k = cfg.chroma * (dx * dx + dy * dy) * 0.5;
                let len = (dx * dx + dy * dy).sqrt().max(1e-4);
                let (ox, oy) = (dx / len * k, dy / len * k / pa.max(0.25));
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let r = sample_bilinear(hdr, w, h, px + ox, py + oy).x;
                let b = sample_bilinear(hdr, w, h, px - ox, py - oy).z;
                tone(v3(r, hdr[i].y, b), cfg)
            } else {
                tone(hdr[i], cfg)
            };
            if cfg.vignette > 0.0 {
                let u = ((x as f32 + 0.5) / w as f32 - 0.5) * 2.0 * aspect.min(2.0) / aspect.max(1.0);
                let v = ((y as f32 + 0.5) / h as f32 - 0.5) * 2.0;
                let r2 = (u * u + v * v) * 0.5;
                d *= 1.0 - cfg.vignette * smoothstep(0.1, 1.0, r2);
            }
            if cfg.grain > 0.0 {
                d += V3::splat((u01(hash2(i as u32, frame)) - 0.5) * cfg.grain);
            }
            *o = d.clamp01();
        }
    });
}

/// Tonemap + grade (no vignette/grain): HDR linear -> display [0,1].
pub fn tone(c: V3, cfg: &RenderCfg) -> V3 {
    let mut d = match cfg.tonemap {
        Tonemap::Agx => agx(c),
        Tonemap::Aces => aces(c).map(linear_to_srgb),
        Tonemap::None => c.map(linear_to_srgb),
    };
    d = d.map(|x| (x - 0.4) * cfg.contrast + 0.4);
    let l = d.luma();
    d = V3::splat(l).lerp(d, cfg.saturation);
    if cfg.tint != [V3::ONE; 3] {
        // split toning on display luma: (1-l)², 2l(1-l), l² sum to one, so equal tints act as one filter
        let l = d.luma().clamp(0.0, 1.0);
        let (ws, wh) = ((1.0 - l) * (1.0 - l), l * l);
        d = d * (cfg.tint[0] * ws + cfg.tint[1] * (1.0 - ws - wh) + cfg.tint[2] * wh);
    }
    d.map(|x| cfg.lift + x * (cfg.gain - cfg.lift)).clamp01()
}

/// The background colour as it appears on screen.
pub fn background_display(scene: &Scene) -> V3 {
    tone(scene.env.background * scene.render.exposure, &scene.render)
}

#[derive(Clone, Copy)]
struct SdfHit {
    z: f32,
    p: V3,
    n: V3,
    o: V3,
    m: u16,
}

/// Ray-march SDF fields and merge them into the raster G-buffer by depth.
#[allow(clippy::too_many_arguments)]
fn march_sdfs(
    g: &mut GBuf,
    hits: &mut [Option<SdfHit>],
    w: usize,
    h: usize,
    scene: &Scene,
    fe: &FrameEval,
    aspect: f32,
    jit: (f32, f32),
) {
    let fwd = (fe.target - fe.eye).norm();
    let mut right = fwd.cross(scene.camera.up);
    if right.len() < 1e-6 {
        right = fwd.cross(v3(1.0, 0.0, 0.0));
    }
    let right = right.norm();
    let up = right.cross(fwd);
    let th = (scene.camera.fov.to_radians() * 0.5).tan();
    let eye = fe.eye;
    let depth = &g.depth;
    par_rows(hits, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = None;
            let nx = ((x as f32 + 0.5 - jit.0) / w as f32) * 2.0 - 1.0;
            let ny = 1.0 - ((y as f32 + 0.5 - jit.1) / h as f32) * 2.0;
            let rd = (fwd + right * (nx * th * aspect) + up * (ny * th)).norm();
            let cos_f = rd.dot(fwd);
            let zbuf = depth[y * w + x];
            let mut best: Option<SdfHit> = None;
            let mut keep = [0u8; 64];
            for f in &fe.sdfs {
                let Some((t0, t1)) = f.bounds_hit(eye, rd) else { continue };
                // march only the balls near this ray; none near = nothing to hit
                let near = f.near_ray(eye, rd, &mut keep);
                if near == Some(0) {
                    continue;
                }
                let keep = &keep[..near.unwrap_or(0)];
                let mut t = t0;
                for _ in 0..64 {
                    let p = eye + rd * t;
                    let d = if near.is_some() { f.dist_in(p, keep) } else { f.dist(p) };
                    if d < 0.0008 * t.max(1.0) {
                        let z = t * cos_f;
                        if z < zbuf && best.is_none_or(|b| z < b.z) {
                            best = Some(SdfHit { z, p, n: f.normal(p), o: p - f.origin, m: f.material as u16 });
                        }
                        break;
                    }
                    t += d * 0.9;
                    if t > t1 {
                        break;
                    }
                }
            }
            *o = best;
        }
    });
    for (i, hit) in hits.iter().enumerate() {
        if let Some(hh) = hit {
            g.depth[i] = hh.z;
            g.pos[i] = hh.p;
            g.prev[i] = hh.p;
            g.nrm[i] = hh.n;
            g.opos[i] = hh.o;
            g.uv[i] = [0.0; 2];
            g.mat[i] = hh.m;
        }
    }
}

/// Thin glass over an already-lit pixel: tinted transmission + Fresnel reflection of sky and lights.
fn glass(scene: &Scene, fe: &FrameEval, gl: &GBuf, caus: &[Vec<f32>], i: usize, behind: V3) -> V3 {
    let m = &scene.materials[gl.mat[i] as usize];
    let p = gl.pos[i];
    let v = (fe.eye - p).norm();
    let mut n = gl.nrm[i];
    if n.dot(v) < 0.0 {
        n = -n;
    }
    let nv = n.dot(v).clamp(0.0, 1.0);
    let f = 0.04 + 0.96 * (1.0 - nv).powi(5);
    let refl = (-v).reflect(n);
    let rough = m.roughness.max(0.03);
    let mut spec = scene.env.sky(refl) * f;
    for l in &fe.lights {
        let (ldir, rad) = match l.kind {
            LightKind::Directional => (-l.dir, l.radiance),
            LightKind::Softbox => ((l.pos - p).norm(), l.radiance),
            LightKind::Point | LightKind::Spot => {
                let d = l.pos - p;
                let d2 = d.dot(d);
                (d.norm(), l.radiance / (d2 + l.soft * l.soft + 1e-4))
            }
        };
        spec += ggx(n, v, ldir, rough, V3::splat(0.04)) * rad;
    }
    let s = surface(m, gl.opos[i], gl.uv[i], fe.t, &caus[gl.mat[i] as usize]);
    behind * (m.base * (m.transmission * (1.0 - f))) + spec + m.emissive * s.emit_map * fe.strength[gl.mat[i] as usize]
}

/// Camera basis for ray generation: (forward, right * tan * aspect, up * tan).
pub(crate) struct CamBasis {
    fwd: V3,
    rx: V3,
    uy: V3,
}

fn cam_basis(scene: &Scene, fe: &FrameEval, aspect: f32) -> CamBasis {
    let fwd = (fe.target - fe.eye).norm();
    let mut right = fwd.cross(scene.camera.up);
    if right.len() < 1e-6 {
        right = fwd.cross(v3(1.0, 0.0, 0.0));
    }
    let right = right.norm();
    let up = right.cross(fwd);
    let th = (scene.camera.fov.to_radians() * 0.5).tan();
    CamBasis { fwd, rx: right * (th * aspect), uy: up * th }
}

/// One shadow-map tap (no filtering): 1 = lit.
#[inline]
fn shadow_tap(sm: &ShadowMap, p: V3) -> f32 {
    let (fx, fy, d) = sm.map(p);
    let (x, y) = (fx as i64, fy as i64);
    if x < 0 || y < 0 || x >= SHADOW_SIZE as i64 || y >= SHADOW_SIZE as i64 {
        return 1.0;
    }
    if sm.depth[y as usize * SHADOW_SIZE + x as usize] >= d - sm.texel * 2.0 {
        1.0
    } else {
        0.0
    }
}

/// Ray-march lit fog from the eye to the surface (or `far`), using shadow maps for light shafts.
#[allow(clippy::too_many_arguments)]
fn volume(
    scene: &Scene,
    fe: &FrameEval,
    shadows: &[Option<ShadowMap>],
    g: &GBuf,
    b: &CamBasis,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    frame: u32,
) -> (V3, f32) {
    let vol = &scene.env.volume;
    let i = y * w + x;
    let eye = fe.eye;
    let (rd, dist) = if g.mat[i] == BG {
        let nx = ((x as f32 + 0.5) / w as f32) * 2.0 - 1.0;
        let ny = 1.0 - ((y as f32 + 0.5) / h as f32) * 2.0;
        ((b.fwd + b.rx * nx + b.uy * ny).norm(), vol.far)
    } else {
        let d = g.pos[i] - eye;
        let l = d.len();
        (d / l.max(1e-6), l)
    };
    let steps = vol.steps;
    let dt = dist / steps as f32;
    let jitter = u01(hash2(i as u32, frame.wrapping_mul(7919)));
    let gg = vol.anisotropy;
    let phase = |c: f32| {
        let q = (1.0 + gg * gg - 2.0 * gg * c).max(1e-4);
        (1.0 - gg * gg) / (4.0 * PI * q * q.sqrt()) // q^1.5 without powf
    };
    let mut trans = 1.0f32;
    let mut scat = V3::ZERO;
    for k in 0..steps {
        let t = (k as f32 + jitter) * dt;
        let p = eye + rd * t;
        let dens = vol.density * (-(p.y - vol.height).max(0.0) * vol.falloff).exp();
        if dens <= 1e-6 {
            continue;
        }
        let mut li = V3::ZERO;
        for (li_ix, l) in fe.lights.iter().enumerate() {
            let (ldir, rad) = match l.kind {
                LightKind::Directional => (-l.dir, l.radiance),
                LightKind::Softbox | LightKind::Spot => {
                    let d = l.pos - p;
                    let dl = d.len();
                    let win = (1.0 - (dl / l.range).powi(4)).clamp(0.0, 1.0).powi(2);
                    (d / dl.max(1e-6), l.radiance * win)
                }
                LightKind::Point => {
                    let d = l.pos - p;
                    let d2 = d.dot(d);
                    (d / d2.sqrt().max(1e-6), l.radiance / (d2 + l.soft * l.soft + 1e-3))
                }
            };
            let vis = match &shadows[li_ix] {
                Some(sm) => shadow_tap(sm, p),
                None => 1.0,
            };
            if vis > 0.0 {
                li += rad * (vis * phase(rd.dot(ldir)));
            }
        }
        let st = (-dens * dt).exp();
        // energy-conserving integration of in-scatter over the step
        scat += vol.color * li * (trans * (1.0 - st));
        trans *= st;
        if trans < 0.01 {
            break;
        }
    }
    (scat, trans)
}

/// Background sky: the environment gradient plus a soft disc for each directional light.
fn sky_color(scene: &Scene, fe: &FrameEval, rd: V3) -> V3 {
    let env = &scene.env;
    let mut c = env.sky_raw(rd);
    for l in &fe.lights {
        if l.kind == LightKind::Directional {
            let cs = rd.dot(-l.dir);
            c += l.radiance * (smoothstep(0.9990, 0.9997, cs) * 4.0 + smoothstep(0.96, 1.0, cs).powi(6) * 0.25);
        }
    }
    c
}

/// Hash of every shadow caster's transform (shadow maps are reused while it is unchanged).
/// Scale from a fire's summed emission (radiance per metre x cell volume) to the radiance of its point lights.
const FIRE_LIGHT: f32 = 22.0;
/// The same for the room light at the fire's opening.
const FIRE_ROOM_LIGHT: f32 = 160.0;

/// Ray vs axis-aligned box: entry and exit distances (entry clamped to 0).
fn ray_box(ro: V3, rd: V3, lo: V3, hi: V3) -> Option<(f32, f32)> {
    let inv = v3(1.0 / rd.x, 1.0 / rd.y, 1.0 / rd.z);
    let a = (lo - ro) * inv;
    let b = (hi - ro) * inv;
    let (n, f) = (a.min(b), a.max(b));
    let t0 = n.x.max(n.y).max(n.z).max(0.0);
    let t1 = f.x.min(f.y).min(f.z);
    (t1 > t0).then_some((t0, t1))
}

fn caster_key(scene: &Scene, fe: &FrameEval) -> u32 {
    let mut h = 0x9e37_79b9u32;
    for (i, n) in scene.nodes.iter().enumerate() {
        if !n.visible || !n.cast_shadow {
            continue;
        }
        for v in fe.world[i].m.iter() {
            h = hash2(h, v.to_bits());
        }
    }
    h
}

/// Depth of field as a gather: each pixel averages a golden-angle disk sized by its own circle of
/// confusion. Taps nearer than the centre only count where their own blur reaches it, so a sharp
/// subject does not smear over a blurred background. (Blurred foreground does not spill onto sharp
/// pixels behind it; fine at terminal resolution.)
#[allow(clippy::too_many_arguments)]
fn dof(
    src: &[V3],
    dst: &mut [V3],
    depth: &[f32],
    w: usize,
    h: usize,
    focus: f32,
    radius: f32,
    pa: f32,
    cocs: &mut Vec<f32>,
) {
    const TAPS: usize = 20;
    let max_r = radius.min(10.0);
    let coc = |z: f32| if z.is_finite() { (radius * (1.0 - focus / z).abs()).min(max_r) } else { max_r };
    // per-pixel circle of confusion once (one division per pixel, not one per tap)
    cocs.clear();
    cocs.resize(w * h, 0.0);
    par_rows(cocs, w, |y, row| {
        for (o, &z) in row.iter_mut().zip(&depth[y * w..]) {
            *o = coc(z);
        }
    });
    let cocs = &*cocs;
    // golden-angle disk: unit offsets (x, y-with-pixel-aspect) and radii, computed once per frame
    let taps: [(f32, f32, f32); TAPS] = std::array::from_fn(|k| {
        let r = ((k as f32 + 0.5) / TAPS as f32).sqrt();
        let a = k as f32 * 2.399_963;
        (a.cos() * r, a.sin() * r / pa.max(0.25), r)
    });
    par_rows(dst, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let z0 = depth[i];
            let c0 = cocs[i];
            if c0 < 0.4 {
                *o = src[i];
                continue;
            }
            let (mut acc, mut wsum) = (src[i], 1.0);
            for &(tx, ty, r) in &taps {
                let d = r * c0;
                let sx = x as f32 + tx * c0;
                let sy = y as f32 + ty * c0;
                if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
                    continue;
                }
                let q = sy as usize * w + sx as usize;
                let zq = depth[q];
                let wt = if zq + 1e-3 < z0 { (cocs[q] - d + 0.5).clamp(0.0, 1.0) } else { 1.0 };
                acc += src[q] * wt;
                wsum += wt;
            }
            *o = acc / wsum;
        }
    });
}

/// Texels per period of a baked caustic table: fine enough that bilinear filtering keeps the bright lines.
const CAUSTIC_N: usize = 96;

/// Bilinear lookup with wrap-around in a baked caustic period (texel centres at (i + 0.5) / N).
#[inline]
fn caustic_tab(tab: &[f32], u: f32, v: f32) -> f32 {
    const N: i32 = CAUSTIC_N as i32;
    let (fu, fv) = (u * N as f32 - 0.5, v * N as f32 - 0.5);
    let (x0, y0) = (fu.floor(), fv.floor());
    let (tx, ty) = (fu - x0, fv - y0);
    let (x0, y0) = ((x0 as i32).rem_euclid(N), (y0 as i32).rem_euclid(N));
    let (x1, y1) = ((x0 + 1) % N, (y0 + 1) % N);
    let at = |x: i32, y: i32| tab[(y * N + x) as usize];
    let a = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * tx;
    let b = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * tx;
    a + (b - a) * ty
}

/// Tileable water-caustic brightness (0..~1) at (u, v), time t: a few rounds of domain warping whose
/// inverse-distance sum peaks along thin bright filaments.
fn caustic(u: f32, v: f32, t: f32) -> f32 {
    // Same field as `caustic_ref` (the classic "tileable water caustic" iteration), but every trig call there
    // takes an argument near -250, where libm pays for a slow range reduction. Shifting by 78 pi (39 periods)
    // keeps the arguments within a few radians, and angle-addition turns six calls per step into two sincos.
    const SHIFT: f32 = 250.0 - 78.0 * PI;
    let tau = 2.0 * PI;
    let (mu, mv) = ((u * tau).rem_euclid(tau), (v * tau).rem_euclid(tau));
    let (px, py) = (mu - 250.0, mv - 250.0);
    let (qx, qy) = (mu - SHIFT, mv - SHIFT); // px, py less 39 whole periods
    let (mut sx, mut cx) = sincos(qx);
    let (mut sy, mut cy) = sincos(qy);
    let mut c = 1.0f32;
    let inten = 0.005f32;
    for n in 0..4 {
        let tt = t * (1.0 - 3.5 / (n as f32 + 1.0));
        let (st, ct) = sincos(tt);
        // cos(tt - ix) + sin(tt + iy), sin(tt - iy) + cos(tt + ix)
        let nx = (ct * cx + st * sx) + (st * cy + ct * sy);
        let ny = (st * cy - ct * sy) + (ct * cx - st * sx);
        (sx, cx) = sincos(qx + nx);
        (sy, cy) = sincos(qy + ny);
        // sin(ix + tt), cos(iy + tt)
        let a = px * inten / (sx * ct + cx * st);
        let b = py * inten / (cy * ct - sy * st);
        c += 1.0 / (a * a + b * b).sqrt().max(1e-4);
    }
    c /= 4.0;
    let c = (1.17 - c.powf(1.4)).max(0.0);
    c.powi(8).min(2.0)
}

/// sin and cos together, to about 1e-7 for arguments within a few hundred radians: one quadrant reduction
/// (pi/2 split in three parts, Cody-Waite, as in Cephes) and two short Taylor polynomials on [-pi/4, pi/4].
#[inline]
fn sincos(x: f32) -> (f32, f32) {
    const MAGIC: f32 = 12_582_912.0; // 1.5 * 2^23: adding it rounds to the nearest integer
    let q = (x * std::f32::consts::FRAC_2_PI + MAGIC) - MAGIC;
    let r = ((x - q * 1.570_312_5) - q * 4.837_513e-4) - q * 7.549_79e-8;
    let r2 = r * r;
    let s = r + r * r2 * (-0.166_666_67 + r2 * (0.008_333_331 + r2 * -0.000_198_412_7));
    let c = 1.0 + r2 * (-0.5 + r2 * (0.041_666_668 + r2 * (-0.001_388_888_9 + r2 * 2.480_158_7e-5)));
    match q as i32 & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Motion blur as a gather along each pixel's neighbourhood-max velocity (McGuire et al. 2012, "A
/// reconstruction filter for plausible motion blur"): tiles of 8x8 keep their largest motion, each pixel
/// takes the largest of its 3x3 tiles, then samples along it. A sample counts if it is in front and its own
/// motion reaches this pixel, if it is behind and this pixel's motion reaches it, or if both are blurred
/// across each other; so moving edges smear over a sharp background and a static background stays sharp.
#[allow(clippy::too_many_arguments)]
fn motion_blur(
    src: &[V3],
    dst: &mut [V3],
    vel: &[(f32, f32)],
    depth: &[f32],
    w: usize,
    h: usize,
    shutter: f32,
    frame: u32,
) {
    const TILE: usize = 8;
    const N: usize = 12;
    let (tw, th) = (w.div_ceil(TILE), h.div_ceil(TILE));
    let len2 = |v: (f32, f32)| v.0 * v.0 + v.1 * v.1;
    let mut tmax = vec![(0.0f32, 0.0f32); tw * th];
    for ty in 0..th {
        for tx in 0..tw {
            let mut best = (0.0, 0.0);
            for y in ty * TILE..((ty + 1) * TILE).min(h) {
                for x in tx * TILE..((tx + 1) * TILE).min(w) {
                    let v = vel[y * w + x];
                    if len2(v) > len2(best) {
                        best = v;
                    }
                }
            }
            tmax[ty * tw + tx] = (best.0 * shutter, best.1 * shutter);
        }
    }
    let mut nmax = vec![(0.0f32, 0.0f32); tw * th];
    for ty in 0..th {
        for tx in 0..tw {
            let mut best = (0.0, 0.0);
            for yy in ty.saturating_sub(1)..(ty + 2).min(th) {
                for xx in tx.saturating_sub(1)..(tx + 2).min(tw) {
                    if len2(tmax[yy * tw + xx]) > len2(best) {
                        best = tmax[yy * tw + xx];
                    }
                }
            }
            nmax[ty * tw + tx] = best;
        }
    }
    // a sample is in front of another when nearer by more than a small relative margin
    let front = |za: f32, zb: f32| -> f32 {
        if !za.is_finite() {
            return 0.0;
        }
        if !zb.is_finite() {
            return 1.0;
        }
        (1.0 - (za - zb) / (0.02 * zb + 0.01)).clamp(0.0, 1.0)
    };
    let cone = |d: f32, v: f32| (1.0 - d / v.max(1e-3)).clamp(0.0, 1.0);
    let cyl = |d: f32, v: f32| 1.0 - smoothstep(0.95 * v, 1.05 * v + 1e-3, d);
    par_rows(dst, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let vn = nmax[(y / TILE) * tw + x / TILE];
            let ln = len2(vn).sqrt();
            if ln < 0.5 {
                *o = src[i];
                continue;
            }
            let zc = depth[i];
            let vc = len2(vel[i]).sqrt() * shutter;
            let wc = 1.0 / vc.max(1.0);
            let (mut sum, mut wsum) = (src[i] * wc, wc);
            // per-pixel jitter of the sample positions, so banding becomes fine noise
            let j = (hash2(x as u32 ^ frame.wrapping_mul(7), y as u32) & 1023) as f32 / 1024.0 - 0.5;
            for k in 0..N {
                let t = ((k as f32 + 0.5 + j) / N as f32 - 0.5).clamp(-0.5, 0.5);
                let (sx, sy) = (x as f32 + vn.0 * t, y as f32 + vn.1 * t);
                if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
                    continue;
                }
                let s = sy as usize * w + sx as usize;
                let d = ln * t.abs();
                let vs = len2(vel[s]).sqrt() * shutter;
                let zs = depth[s];
                let a = front(zs, zc) * cone(d, vs) + front(zc, zs) * cone(d, vc) + cyl(d, vs) * cyl(d, vc) * 2.0;
                sum += src[s] * a;
                wsum += a;
            }
            *o = sum / wsum;
        }
    });
}

/// Lens effects on the HDR frame. Streaks: the bright pass smeared horizontally by a two-way exponential
/// (IIR) filter per row, so a streak a third of the frame long costs O(w) per row; tinted cool like an
/// anamorphic lens. Ghosts: the blurred bright pass at quarter resolution, sampled along the line through
/// the frame centre (three ghosts, red / green / blue slightly apart), faded towards the edges.
fn lens(hdr: &mut [V3], w: usize, h: usize, streaks: f32, flare: f32, threshold: f32) {
    // only the hottest light makes lens artefacts: a higher knee than bloom, squared so glows stay out
    let knee = (threshold * 2.0).max(1.5);
    let bright: Vec<V3> = hdr
        .iter()
        .map(|c| {
            let l = c.max_c();
            let k = ((l - knee) / (l + 1e-4)).max(0.0);
            *c * (k * k)
        })
        .collect();
    if streaks > 0.0 {
        let decay = (-1.0 / (0.06 * w as f32).max(1.0)).exp();
        let norm = (1.0 - decay) * 0.5;
        let tint = v3(0.55, 0.7, 1.0);
        let b = &bright;
        par_rows(hdr, w, |y, row| {
            let src = &b[y * w..(y + 1) * w];
            let mut fwd = vec![V3::ZERO; w];
            let mut acc = V3::ZERO;
            for x in 0..w {
                acc = acc * decay + src[x];
                fwd[x] = acc;
            }
            acc = V3::ZERO;
            for x in (0..w).rev() {
                acc = acc * decay + src[x];
                // the pixel itself is in both passes: count it once
                let s = fwd[x] + acc - src[x];
                row[x] += v3(s.luma(), s.luma(), s.luma()).lerp(s, 0.3) * tint * (norm * streaks);
            }
        });
    }
    if flare > 0.0 {
        let (mut q, mut qw, mut qh) = downsample(&bright, w, h);
        for _ in 0..1 {
            let (d, dw, dh) = downsample(&q, qw, qh);
            (q, qw, qh) = (d, dw, dh);
        }
        let mut tmp = Vec::new();
        blur3(&mut q, qw, qh, &mut tmp);
        blur3(&mut q, qw, qh, &mut tmp);
        let q = &q;
        par_rows(hdr, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let (u, v) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                let (gx, gy) = (0.5 - u, 0.5 - v);
                let mut s = V3::ZERO;
                for (k, scale) in [(0usize, 1.0f32), (1, 0.55), (2, -0.35)] {
                    let mut c = V3::ZERO;
                    for (ch, spread) in [(0usize, 1.04f32), (1, 1.0), (2, 0.96)] {
                        let su = 0.5 - gx * scale * spread;
                        let sv = 0.5 - gy * scale * spread;
                        if !(0.0..1.0).contains(&su) || !(0.0..1.0).contains(&sv) {
                            continue;
                        }
                        let p = sample_bilinear(q, qw, qh, su * qw as f32, sv * qh as f32);
                        let val = [p.x, p.y, p.z][ch];
                        match ch {
                            0 => c.x = val,
                            1 => c.y = val,
                            _ => c.z = val,
                        }
                    }
                    // ghosts fade towards the frame edge
                    let r = ((gx * scale).powi(2) + (gy * scale).powi(2)).sqrt();
                    s += c * (1.0 - smoothstep(0.2, 0.7, r)) * [0.5, 0.35, 0.25][k];
                }
                *o += s * flare;
            }
        });
    }
}

#[cfg(test)]
mod fast_math_tests {
    #[test]
    fn acos_fast_is_close() {
        let worst = (-1000..=1000)
            .map(|k| k as f32 / 1000.0)
            .map(|x| (super::acos_fast(x) - x.acos()).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 1e-4, "worst {worst}");
    }

    #[test]
    fn sincos_is_close() {
        let worst = (-40000..=40000)
            .map(|k| k as f32 / 100.0)
            .map(|x| {
                let (s, c) = super::sincos(x);
                (s - x.sin()).abs().max((c - x.cos()).abs())
            })
            .fold(0.0f32, f32::max);
        assert!(worst < 1e-6, "worst {worst}");
    }

    /// The direct form of `caustic`: libm trig at the original arguments.
    fn caustic_ref(u: f32, v: f32, t: f32) -> f32 {
        let tau = 2.0 * std::f32::consts::PI;
        let (px, py) = ((u * tau).rem_euclid(tau) - 250.0, (v * tau).rem_euclid(tau) - 250.0);
        let (mut ix, mut iy) = (px, py);
        let mut c = 1.0f32;
        for n in 0..4 {
            let tt = t * (1.0 - 3.5 / (n as f32 + 1.0));
            let (nx, ny) = ((tt - ix).cos() + (tt + iy).sin(), (tt - iy).sin() + (tt + ix).cos());
            ix = px + nx;
            iy = py + ny;
            let a = px / ((ix + tt).sin() / 0.005);
            let b = py / ((iy + tt).cos() / 0.005);
            c += 1.0 / (a * a + b * b).sqrt().max(1e-4);
        }
        c /= 4.0;
        (1.17 - c.powf(1.4)).max(0.0).powi(8).min(2.0)
    }

    #[test]
    fn caustic_matches_direct_form() {
        let (mut worst, mut sum, mut n) = (0.0f32, 0.0f32, 0);
        for t in [0.0f32, 1.7, 13.0, 95.5] {
            for i in 0..200 {
                for j in 0..200 {
                    let (u, v) = (i as f32 / 97.0 - 1.0, j as f32 / 89.0 - 1.0);
                    let d = (super::caustic(u, v, t) - caustic_ref(u, v, t)).abs();
                    worst = worst.max(d);
                    sum += d;
                    n += 1;
                }
            }
        }
        // the old arguments near -250 carry ~1e-5 rounding of their own, so the two forms agree only closely
        assert!(sum / (n as f32) < 1e-4 && worst < 0.05, "mean {} worst {worst}", sum / n as f32);
    }
}
