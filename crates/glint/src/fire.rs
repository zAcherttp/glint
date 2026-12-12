//! Fire: a small Eulerian combustion solver, rendered as a blackbody emission volume.
//!
//! The grid is collocated (every field at cell centres), in cell units: positions in cells, velocity in cells
//! per second. Each fixed step of 1/40 s:
//!
//! 1. advection: velocity semi-Lagrangian; temperature, soot and fuel with MacCormack (a forward and a backward
//!    semi-Lagrangian pass, half the round-trip error added back, clamped to the source cell's neighbourhood so
//!    it cannot overshoot) which keeps the thin flame sheets sharp instead of blurring them a cell per step;
//! 2. combustion: fuel is fed along the `sources` (log tops) with a supply that flickers along each source and
//!    in time, so the flame breaks into separate tongues; fuel above ignition burns at a fixed rate, releasing
//!    heat and soot, and the burnt gas expands (Nguyen, Fedkiw & Jensen 2002: the expansion is a divergence
//!    source, so flames push outward and lick around the logs); temperature falls as dT/dt = -c T^4
//!    (radiative cooling, integrated exactly), so the hot core lasts and the tips cool fast;
//! 3. forces: buoyancy from heat, soot weight, wind, a swirl that stirs only hot gas, and vorticity confinement
//!    (Fedkiw, Stam & Jensen 2001), which puts back the small curls numerical diffusion takes away;
//! 4. projection: Jacobi on the pressure Poisson equation, warm-started from the last step's pressure (the
//!    field changes little in 1/40 s, so a few iterations converge where a cold start would need many). Floor,
//!    back and side walls are solid; the top and the open front of the firebox let the gas out.
//!
//! Every pass runs over z-slabs in parallel. Nothing allocates after the sim is created.

use crate::math::{hash2, noise3, smoothstep, v3, V3};
use crate::render::par_rows;
use crate::scene::Track;
use std::sync::OnceLock;

/// Fixed simulation step (s): the sim runs the same at any frame rate, and golden frames are reproducible.
pub const STEP: f32 = 1.0 / 30.0;
const JACOBI: usize = 14;
/// below this temperature fuel does not burn (a source keeps its own cells lit)
const IGNITE: f32 = 0.18;

/// A `[fire NAME]` section.
#[derive(Clone, Debug)]
pub struct FireCfg {
    pub name: String,
    /// centre of the box's floor
    pub pos: Track,
    /// full extents of the simulated box (m)
    pub size: V3,
    /// cells along the height (the other axes follow at the same cell size)
    pub res: usize,
    /// fuel lines in metres relative to `pos`: (start, end, radius)
    pub sources: Vec<(V3, V3, f32)>,
    /// fuel fed per second at a source's core
    pub fuel: f32,
    /// fraction of the fuel above ignition burnt per second
    pub burn: f32,
    /// temperature gained per unit of fuel burnt
    pub heat: f32,
    /// volume the burnt gas expands by (divergence per unit of fuel)
    pub expansion: f32,
    /// upward acceleration per unit temperature (m/s^2)
    pub buoyancy: f32,
    pub vorticity: f32,
    /// radiative cooling constant c in dT/dt = -c T^4
    pub cooling: f32,
    /// soot made per unit of fuel burnt, and how fast it thins (1/s)
    pub smoke: f32,
    pub smoke_fade: f32,
    /// extinction per metre per unit of soot
    pub soot: f32,
    /// swirl acceleration in hot gas (m/s^2)
    pub turbulence: f32,
    pub wind: V3,
    /// emission scale
    pub intensity: f32,
    /// colour multiplier for the blue base where fuel is burning
    pub blue: f32,
    /// strength of the point lights that carry the fire's light into the room (0 = none)
    pub light: f32,
    /// heat-shimmer strength (screen-space refraction of what is behind the hot air)
    pub haze: f32,
    pub seed: u32,
}

impl FireCfg {
    /// Grid size (cells) and cell size (m).
    pub fn dims(&self) -> (usize, usize, usize, f32) {
        let ny = self.res.clamp(8, 160);
        let cell = self.size.y.max(0.01) / ny as f32;
        let nx = ((self.size.x / cell).round() as usize).clamp(4, 256);
        let nz = ((self.size.z / cell).round() as usize).clamp(4, 256);
        (nx, ny, nz, cell)
    }

    fn key(&self) -> u64 {
        let (nx, ny, nz, cell) = self.dims();
        let mut h = hash2(nx as u32, ny as u32) ^ hash2(nz as u32, cell.to_bits());
        for (a, b, r) in &self.sources {
            for v in [a.x, a.y, a.z, b.x, b.y, b.z, *r] {
                h = hash2(h, v.to_bits());
            }
        }
        (h as u64) << 32 | self.seed as u64
    }
}

/// What the renderer needs per cell: emitted radiance per metre (linear RGB), extinction per metre, and the
/// temperature (for heat shimmer).
pub type Look = [f32; 5];

/// A point light standing in for a third of the fire (left, middle, right): position (world) and radiance.
#[derive(Clone, Copy, Default, Debug)]
pub struct FireLight {
    pub pos: V3,
    pub radiance: V3,
}

pub struct FireSim {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    /// metres per cell
    pub cell: f32,
    vel: Vec<[f32; 3]>,
    vel2: Vec<[f32; 3]>,
    /// temperature, soot, fuel, fuel burnt this step
    q: Vec<[f32; 4]>,
    q2: Vec<[f32; 4]>,
    q3: Vec<[f32; 4]>,
    p: Vec<f32>,
    p2: Vec<f32>,
    div: Vec<f32>,
    /// curl and its length
    curl: Vec<[f32; 4]>,
    /// per cell: source weight (0 = not a source) and position along the source (for the flicker noise)
    src: Vec<[f32; 2]>,
    pub look: Vec<Look>,
    /// cells holding anything visible: lo (inclusive), hi (exclusive); None while the fire is out
    pub active: Option<([usize; 3], [usize; 3])>,
    pub lights: [FireLight; 3],
    acc: f32,
    pub time: f32,
    key: u64,
}

impl FireSim {
    /// A fire burning steadily at scene time `t` (the solver pre-rolls the 1.5 s before it).
    pub fn new(cfg: &FireCfg, t: f32) -> FireSim {
        let (nx, ny, nz, cell) = cfg.dims();
        let n = nx * ny * nz;
        let mut src = vec![[0.0f32; 2]; n];
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    // cell centre in metres relative to the box floor's centre
                    let c = v3(
                        (x as f32 + 0.5) * cell - cfg.size.x * 0.5,
                        (y as f32 + 0.5) * cell,
                        (z as f32 + 0.5) * cell - cfg.size.z * 0.5,
                    );
                    let mut best = [0.0f32; 2];
                    for (k, (a, b, r)) in cfg.sources.iter().enumerate() {
                        let ab = *b - *a;
                        let s = ((c - *a).dot(ab) / ab.dot(ab).max(1e-9)).clamp(0.0, 1.0);
                        let d = (c - (*a + ab * s)).len();
                        let w = 1.0 - smoothstep(r * 0.4, *r, d);
                        if w > best[0] {
                            best = [w, s * ab.len() + k as f32 * 7.31];
                        }
                    }
                    src[x + nx * (y + ny * z)] = best;
                }
            }
        }
        let mut sim = FireSim {
            nx,
            ny,
            nz,
            cell,
            vel: vec![[0.0; 3]; n],
            vel2: vec![[0.0; 3]; n],
            q: vec![[0.0; 4]; n],
            q2: vec![[0.0; 4]; n],
            q3: vec![[0.0; 4]; n],
            p: vec![0.0; n],
            p2: vec![0.0; n],
            div: vec![0.0; n],
            curl: vec![[0.0; 4]; n],
            src,
            look: vec![[0.0; 5]; n],
            active: None,
            lights: [FireLight::default(); 3],
            acc: 0.0,
            time: t - 1.5,
            key: cfg.key(),
        };
        // light the fire before the first frame: a second and a half brings it to a steady burn
        for _ in 0..60 {
            sim.step(cfg);
        }
        sim
    }

    /// Whether this sim was made for `cfg`'s grid and sources (otherwise make a new one).
    pub fn fits(&self, cfg: &FireCfg) -> bool {
        self.key == cfg.key()
    }

    /// Advance by `dt` seconds of fixed steps (at most 3 per frame; a longer stall is dropped), then refresh
    /// the render look, the active bounds and the lights. `origin` is the world position of the box's floor
    /// centre this frame.
    pub fn advance(&mut self, cfg: &FireCfg, dt: f32, origin: V3) {
        self.acc += dt.clamp(0.0, 0.25);
        let mut n = 0;
        while self.acc >= STEP && n < 3 {
            self.step(cfg);
            self.acc -= STEP;
            n += 1;
        }
        if n == 3 {
            self.acc = 0.0;
        }
        self.refresh(cfg, origin);
    }

    fn step(&mut self, cfg: &FireCfg) {
        let d = (self.nx, self.ny, self.nz);
        let slab = self.nx * self.ny;
        let cell = self.cell;
        let h = STEP;

        // 1. advection
        {
            let vel = &self.vel;
            par_rows(&mut self.vel2, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let (x, y) = (k % d.0, k / d.0);
                    let v = vel[k + z * slab];
                    let p = v3(x as f32 - v[0] * h, y as f32 - v[1] * h, z as f32 - v[2] * h);
                    *o = tri(vel, d, p);
                }
            });
        }
        std::mem::swap(&mut self.vel, &mut self.vel2);
        {
            // MacCormack on the scalars, all four at once
            let (vel, q) = (&self.vel, &self.q);
            par_rows(&mut self.q2, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let (x, y) = (k % d.0, k / d.0);
                    let v = vel[k + z * slab];
                    let p = v3(x as f32 - v[0] * h, y as f32 - v[1] * h, z as f32 - v[2] * h);
                    *o = scale4(tri(q, d, p), inflow(d, p));
                }
            });
            let q2 = &self.q2;
            par_rows(&mut self.q3, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let (x, y) = (k % d.0, k / d.0);
                    let i = k + z * slab;
                    let v = vel[i];
                    let p = v3(x as f32 - v[0] * h, y as f32 - v[1] * h, z as f32 - v[2] * h);
                    let fwd = q2[i];
                    if inflow(d, p) < 1.0 {
                        *o = fwd;
                        continue;
                    }
                    let (mn, mx) = tri_mm(q, d, p);
                    // the backward trace of the forward result, back to this cell
                    let pf = v3(x as f32 + v[0] * h, y as f32 + v[1] * h, z as f32 + v[2] * h);
                    let (orig, back) = (q[i], tri(q2, d, pf));
                    let mut r = [0.0; 4];
                    for c in 0..4 {
                        r[c] = (fwd[c] + 0.5 * (orig[c] - back[c])).clamp(mn[c], mx[c]);
                    }
                    *o = r;
                }
            });
        }
        std::mem::swap(&mut self.q, &mut self.q3);

        // 2. combustion, cooling, soot
        {
            let src = &self.src;
            let t = self.time;
            let seed_off = (self.key & 0xffff) as f32 * 0.013;
            let keep_burn = 1.0 - (-cfg.burn * h).exp();
            let soot_keep = (-cfg.smoke_fade * h).exp();
            // plus a linear loss (mixing with cool air), so flame tips end instead of lingering warm
            let lin_keep = (-cfg.cooling * h).exp();
            par_rows(&mut self.q, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let [mut temp, mut soot, mut fuel, _] = *o;
                    let [w, a] = src[k + z * slab];
                    if w == 0.0 && temp < 1e-4 && fuel < 1e-6 {
                        // cold, unburnt air: only the soot thins
                        *o = [temp, soot * soot_keep, fuel, 0.0];
                        continue;
                    }
                    if w > 0.0 {
                        // the supply flickers along each source and in time: separate tongues that rise, merge
                        // and die back, plus a slow breathing of the whole fire
                        let n = noise3(v3(a * 7.0 + seed_off, t * 2.1, z as f32 * 0.07));
                        let breathe = 0.75 + 0.25 * (t * 0.9 + seed_off).sin() * (t * 0.37).cos();
                        let gust = (0.3 + 2.2 * n * n) * breathe;
                        fuel += cfg.fuel * w * gust * h;
                        temp = temp.max(0.45 * w); // pilot: the embers keep the base alight
                    }
                    let mut b = 0.0;
                    if temp > IGNITE && fuel > 0.0 {
                        b = fuel * keep_burn;
                        fuel -= b;
                        temp += b * cfg.heat;
                        soot += b * cfg.smoke;
                    }
                    // dT/dt = -c T^4, exactly: T / (1 + 3 c T^3 h)^(1/3)
                    temp /= (1.0 + 3.0 * cfg.cooling * temp * temp * temp * h).cbrt();
                    temp *= lin_keep;
                    soot *= soot_keep;
                    *o = [temp, soot, fuel, b];
                }
            });
        }

        // 3. forces: buoyancy, soot weight, wind, swirl in hot gas, vorticity confinement
        {
            let vel = &self.vel;
            par_rows(&mut self.curl, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let (x, y) = (k % d.0, k / d.0);
                    let nb = nb6(d, x, y, z);
                    let (xp, xm, yp, ym, zp, zm) =
                        (vel[nb[0]], vel[nb[1]], vel[nb[2]], vel[nb[3]], vel[nb[4]], vel[nb[5]]);
                    let c = [
                        0.5 * ((yp[2] - ym[2]) - (zp[1] - zm[1])),
                        0.5 * ((zp[0] - zm[0]) - (xp[2] - xm[2])),
                        0.5 * ((xp[1] - xm[1]) - (yp[0] - ym[0])),
                    ];
                    *o = [c[0], c[1], c[2], (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt()];
                }
            });
        }
        {
            let (curl, q) = (&self.curl, &self.q);
            let t = self.time;
            let buoy = cfg.buoyancy / cell;
            let turb = cfg.turbulence / cell;
            let wind = cfg.wind * (1.0 / cell);
            let eps = cfg.vorticity;
            par_rows(&mut self.vel, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let (x, y) = (k % d.0, k / d.0);
                    let i = k + z * slab;
                    let [temp, soot, _, _] = q[i];
                    let mut f = wind;
                    f.y += buoy * temp - 0.3 * buoy * soot;
                    // vorticity confinement: push along N x w, N pointing up the |curl| gradient
                    let nb = nb6(d, x, y, z);
                    let m = |j: usize| curl[nb[j]][3];
                    let eta = v3(m(0) - m(1), m(2) - m(3), m(4) - m(5));
                    let el = eta.len();
                    let w = curl[i];
                    if el > 1e-6 {
                        let nn = eta * (1.0 / el);
                        let wv = v3(w[0], w[1], w[2]);
                        f += nn.cross(wv) * eps;
                    }
                    // a slow swirl that only stirs hot gas: flames sway and twist without the cold air moving
                    let hot = smoothstep(0.04, 0.5, temp);
                    if hot > 0.0 {
                        // direction from two travelling waves: cheaper than noise and just as aimless to the eye
                        let (fx, fy, fz) = (x as f32, y as f32, z as f32);
                        let a =
                            2.6 * ((fx * 0.21 + fy * 0.13 - t * 1.7).sin() + (fz * 0.27 - fy * 0.11 + t * 1.1).sin());
                        let (sa, ca) = a.sin_cos();
                        f += v3(ca, 0.15, sa) * (turb * hot);
                    }
                    let v = *o;
                    *o = [(v[0] + f.x * h) * 0.998, (v[1] + f.y * h) * 0.998, (v[2] + f.z * h) * 0.998];
                }
            });
        }

        // 4. projection
        {
            let (vel, q) = (&self.vel, &self.q);
            let expand = cfg.expansion / h;
            par_rows(&mut self.div, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let (x, y) = (k % d.0, k / d.0);
                    let i = k + z * slab;
                    let dv = 0.5
                        * ((vel_nb(vel, d, x, y, z, 1, 0, 0)[0] - vel_nb(vel, d, x, y, z, -1, 0, 0)[0])
                            + (vel_nb(vel, d, x, y, z, 0, 1, 0)[1] - vel_nb(vel, d, x, y, z, 0, -1, 0)[1])
                            + (vel_nb(vel, d, x, y, z, 0, 0, 1)[2] - vel_nb(vel, d, x, y, z, 0, 0, -1)[2]));
                    *o = dv - expand * q[i][3];
                }
            });
        }
        for _ in 0..JACOBI {
            let (p, div) = (&self.p, &self.div);
            par_rows(&mut self.p2, slab, |z, s| {
                let edge_z = z == 0 || z == d.2 - 1;
                for (y, row) in s.chunks_mut(d.0).enumerate() {
                    let r0 = (y + d.1 * z) * d.0;
                    let slow = |x: usize| {
                        let i = r0 + x;
                        let pc = p[i];
                        let sum = p_nb(p, d, x, y, z, 1, 0, 0, pc)
                            + p_nb(p, d, x, y, z, -1, 0, 0, pc)
                            + p_nb(p, d, x, y, z, 0, 1, 0, pc)
                            + p_nb(p, d, x, y, z, 0, -1, 0, pc)
                            + p_nb(p, d, x, y, z, 0, 0, 1, pc)
                            + p_nb(p, d, x, y, z, 0, 0, -1, pc);
                        (sum - div[i]) * (1.0 / 6.0)
                    };
                    if edge_z || y == 0 || y == d.1 - 1 {
                        for (x, o) in row.iter_mut().enumerate() {
                            *o = slow(x);
                        }
                        continue;
                    }
                    // interior: plain 7-point stencil, no boundary tests
                    row[0] = slow(0);
                    row[d.0 - 1] = slow(d.0 - 1);
                    for (x, o) in row.iter_mut().enumerate().take(d.0 - 1).skip(1) {
                        let i = r0 + x;
                        let sum = p[i - 1] + p[i + 1] + p[i - d.0] + p[i + d.0] + p[i - slab] + p[i + slab];
                        *o = (sum - div[i]) * (1.0 / 6.0);
                    }
                }
            });
            std::mem::swap(&mut self.p, &mut self.p2);
        }
        {
            let p = &self.p;
            par_rows(&mut self.vel, slab, |z, s| {
                for (k, o) in s.iter_mut().enumerate() {
                    let (x, y) = (k % d.0, k / d.0);
                    let pc = p[k + z * slab];
                    let gx = p_nb(p, d, x, y, z, 1, 0, 0, pc) - p_nb(p, d, x, y, z, -1, 0, 0, pc);
                    let gy = p_nb(p, d, x, y, z, 0, 1, 0, pc) - p_nb(p, d, x, y, z, 0, -1, 0, pc);
                    let gz = p_nb(p, d, x, y, z, 0, 0, 1, pc) - p_nb(p, d, x, y, z, 0, 0, -1, pc);
                    let mut v = [o[0] - 0.5 * gx, o[1] - 0.5 * gy, o[2] - 0.5 * gz];
                    // no flow into the solid walls (sides, floor, back)
                    if x == 0 {
                        v[0] = v[0].max(0.0);
                    }
                    if x == d.0 - 1 {
                        v[0] = v[0].min(0.0);
                    }
                    if y == 0 {
                        v[1] = v[1].max(0.0);
                    }
                    if z == 0 {
                        v[2] = v[2].max(0.0);
                    }
                    *o = v;
                }
            });
        }
        self.time += h;
    }

    /// Render look, active bounds and lights from the current state.
    fn refresh(&mut self, cfg: &FireCfg, origin: V3) {
        let slab = self.nx * self.ny;
        let lut = blackbody_lut();
        let q = &self.q;
        let (intensity, soot_k, blue_k) = (cfg.intensity, cfg.soot, cfg.blue / STEP);
        par_rows(&mut self.look, slab, |z, s| {
            for (k, o) in s.iter_mut().enumerate() {
                let [temp, soot, _, burnt] = q[k + z * slab];
                let e = lut_at(lut, temp);
                // blue base: chemiluminescence where fuel is burning, faint next to the soot glow above it
                let b = burnt * blue_k;
                *o = [
                    (e.x + b * 0.0015) * intensity,
                    (e.y + b * 0.004) * intensity,
                    (e.z + b * 0.014) * intensity,
                    soot * soot_k,
                    temp,
                ];
            }
        });

        // active bounds and the three lights, in one sweep
        let (nx, ny, nz) = (self.nx, self.ny, self.nz);
        let mut lo = [usize::MAX; 3];
        let mut hi = [0usize; 3];
        let mut acc = [(V3::ZERO, V3::ZERO, 0.0f32); 3];
        let base = origin - v3(cfg.size.x * 0.5, 0.0, cfg.size.z * 0.5);
        let vol = self.cell * self.cell * self.cell;
        for z in 0..nz {
            for y in 0..ny {
                let row = &self.look[(y + ny * z) * nx..(y + ny * z + 1) * nx];
                for (x, c) in row.iter().enumerate() {
                    let lum = c[0] + c[1] + c[2];
                    if lum < 1e-3 && c[3] < 1e-3 && c[4] < 0.02 {
                        continue;
                    }
                    lo = [lo[0].min(x), lo[1].min(y), lo[2].min(z)];
                    hi = [hi[0].max(x + 1), hi[1].max(y + 1), hi[2].max(z + 1)];
                    if lum > 1e-3 {
                        let b = (x * 3 / nx).min(2);
                        let p = base
                            + v3(
                                (x as f32 + 0.5) * self.cell,
                                (y as f32 + 0.5) * self.cell,
                                (z as f32 + 0.5) * self.cell,
                            );
                        acc[b].0 += p * lum;
                        acc[b].1 += v3(c[0], c[1], c[2]) * vol;
                        acc[b].2 += lum;
                    }
                }
            }
        }
        self.active = (lo[0] != usize::MAX).then_some((lo, hi));
        for (l, (ps, rad, w)) in self.lights.iter_mut().zip(acc) {
            *l = if w > 0.0 {
                FireLight { pos: ps * (1.0 / w), radiance: rad * cfg.light }
            } else {
                FireLight { pos: origin, radiance: V3::ZERO }
            };
        }
    }

    /// World-space box of the active cells: (lo, hi).
    pub fn active_box(&self, cfg: &FireCfg, origin: V3) -> Option<(V3, V3)> {
        let (lo, hi) = self.active?;
        let base = origin - v3(cfg.size.x * 0.5, 0.0, cfg.size.z * 0.5);
        let c = self.cell;
        Some((
            base + v3(lo[0] as f32 * c, lo[1] as f32 * c, lo[2] as f32 * c),
            base + v3(hi[0] as f32 * c, hi[1] as f32 * c, hi[2] as f32 * c),
        ))
    }

    /// Trilinear look at a world point given in grid coordinates (cell centres at integers).
    #[inline]
    pub fn look_at(&self, g: V3) -> Look {
        tri(&self.look, (self.nx, self.ny, self.nz), g)
    }
}

/// Scale a vector of scalars by the inflow factor (fresh air enters through the open sides).
#[inline]
fn scale4(v: [f32; 4], k: f32) -> [f32; 4] {
    [v[0] * k, v[1] * k, v[2] * k, v[3] * k]
}

/// 1 inside the grid, fading to 0 within a cell beyond the open top and front: gas traced back from there is
/// fresh air.
#[inline]
fn inflow(d: (usize, usize, usize), p: V3) -> f32 {
    let over_top = p.y - (d.1 - 1) as f32;
    let over_front = p.z - (d.2 - 1) as f32;
    (1.0 - over_top.max(over_front).max(0.0)).clamp(0.0, 1.0)
}

/// Indices of the 6 face neighbours (+x, -x, +y, -y, +z, -z), clamped at the grid edge.
#[inline]
fn nb6(d: (usize, usize, usize), x: usize, y: usize, z: usize) -> [usize; 6] {
    let (sy, sz) = (d.0, d.0 * d.1);
    let i = x + d.0 * (y + d.1 * z);
    [
        if x + 1 < d.0 { i + 1 } else { i },
        if x > 0 { i - 1 } else { i },
        if y + 1 < d.1 { i + sy } else { i },
        if y > 0 { i - sy } else { i },
        if z + 1 < d.2 { i + sz } else { i },
        if z > 0 { i - sz } else { i },
    ]
}

#[cfg(test)]
fn clamp_ix(d: (usize, usize, usize), x: usize, y: usize, z: usize, dx: i32, dy: i32, dz: i32) -> usize {
    let cx = (x as i32 + dx).clamp(0, d.0 as i32 - 1) as usize;
    let cy = (y as i32 + dy).clamp(0, d.1 as i32 - 1) as usize;
    let cz = (z as i32 + dz).clamp(0, d.2 as i32 - 1) as usize;
    cx + d.0 * (cy + d.1 * cz)
}

/// Velocity of a neighbour, with the boundary conditions: beyond a solid wall the normal component is zero,
/// beyond an open side (top, front) the velocity carries on unchanged.
#[inline]
#[allow(clippy::too_many_arguments)]
fn vel_nb(
    vel: &[[f32; 3]],
    d: (usize, usize, usize),
    x: usize,
    y: usize,
    z: usize,
    dx: i32,
    dy: i32,
    dz: i32,
) -> [f32; 3] {
    let (ox, oy, oz) = (x as i32 + dx, y as i32 + dy, z as i32 + dz);
    let inside = |a: i32, n: usize| a >= 0 && a < n as i32;
    if inside(ox, d.0) && inside(oy, d.1) && inside(oz, d.2) {
        return vel[ox as usize + d.0 * (oy as usize + d.1 * oz as usize)];
    }
    let mut v = vel[x + d.0 * (y + d.1 * z)];
    if !inside(ox, d.0) {
        v[0] = 0.0;
    }
    if oy < 0 {
        v[1] = 0.0;
    }
    if oz < 0 {
        v[2] = 0.0;
    }
    v
}

/// Pressure of a neighbour: solid walls mirror the cell's own pressure (no gradient into the wall), the open
/// top and front hold the outside air's pressure, 0.
#[inline]
#[allow(clippy::too_many_arguments)]
fn p_nb(p: &[f32], d: (usize, usize, usize), x: usize, y: usize, z: usize, dx: i32, dy: i32, dz: i32, own: f32) -> f32 {
    let (ox, oy, oz) = (x as i32 + dx, y as i32 + dy, z as i32 + dz);
    if oy >= d.1 as i32 || oz >= d.2 as i32 {
        return 0.0;
    }
    if ox < 0 || ox >= d.0 as i32 || oy < 0 || oz < 0 {
        return own;
    }
    p[ox as usize + d.0 * (oy as usize + d.1 * oz as usize)]
}

/// The 8 cells around `p` (grid coordinates, clamped to the grid) and their trilinear weights.
#[inline]
fn corners(d: (usize, usize, usize), p: V3) -> ([usize; 8], [f32; 8]) {
    let (nx, ny, nz) = d;
    let cx = p.x.clamp(0.0, (nx - 1) as f32);
    let cy = p.y.clamp(0.0, (ny - 1) as f32);
    let cz = p.z.clamp(0.0, (nz - 1) as f32);
    let (x0, y0, z0) = ((cx as usize).min(nx - 2), (cy as usize).min(ny - 2), (cz as usize).min(nz - 2));
    let (fx, fy, fz) = (cx - x0 as f32, cy - y0 as f32, cz - z0 as f32);
    let (sy, sz) = (nx, nx * ny);
    let i = x0 + nx * (y0 + ny * z0);
    let (gx, gy, gz) = (1.0 - fx, 1.0 - fy, 1.0 - fz);
    (
        [i, i + 1, i + sy, i + sy + 1, i + sz, i + sz + 1, i + sz + sy, i + sz + sy + 1],
        [
            gx * gy * gz,
            fx * gy * gz,
            gx * fy * gz,
            fx * fy * gz,
            gx * gy * fz,
            fx * gy * fz,
            gx * fy * fz,
            fx * fy * fz,
        ],
    )
}

/// Trilinear sample at `p` (grid coordinates, clamped to the grid).
#[inline]
fn tri<const N: usize>(f: &[[f32; N]], d: (usize, usize, usize), p: V3) -> [f32; N] {
    let (ix, w) = corners(d, p);
    let mut v = [0.0; N];
    for (&j, &wk) in ix.iter().zip(&w) {
        let c = f[j];
        for k in 0..N {
            v[k] += c[k] * wk;
        }
    }
    v
}

/// Min and max of the 8 cells around `p`: the MacCormack limiter.
#[inline]
fn tri_mm<const N: usize>(f: &[[f32; N]], d: (usize, usize, usize), p: V3) -> ([f32; N], [f32; N]) {
    let (ix, _) = corners(d, p);
    let mut mn = [f32::MAX; N];
    let mut mx = [f32::MIN; N];
    for &j in &ix {
        let c = f[j];
        for k in 0..N {
            mn[k] = mn[k].min(c[k]);
            mx[k] = mx[k].max(c[k]);
        }
    }
    (mn, mx)
}

const LUT_N: usize = 512;
const LUT_MAX: f32 = 2.5;

/// Emitted colour per unit temperature, 0..LUT_MAX: sim temperature 1 is about 2000 K.
fn blackbody_lut() -> &'static [V3; LUT_N] {
    static LUT: OnceLock<[V3; LUT_N]> = OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|i| blackbody(i as f32 / (LUT_N - 1) as f32 * LUT_MAX)))
}

#[inline]
fn lut_at(lut: &[V3; LUT_N], t: f32) -> V3 {
    let f = (t.max(0.0) * ((LUT_N - 1) as f32 / LUT_MAX)).min((LUT_N - 1) as f32 - 1e-3);
    let i = f as usize;
    lut[i].lerp(lut[i + 1], f - i as f32)
}

/// Linear-RGB emission of gas at sim temperature `t`: the colour of a blackbody at 900 + 1100 t kelvin (Tanner
/// Helland's fit to the CIE blackbody locus), brightness rising as the visible part of Planck's law does
/// around 1000-2500 K (roughly the 6th power), fading in from nothing below about 1350 K.
pub fn blackbody(t: f32) -> V3 {
    let k = 900.0 + 1100.0 * t;
    let k100 = k / 100.0;
    let r = if k100 <= 66.0 { 255.0 } else { 329.698_73 * (k100 - 60.0).powf(-0.133_204_76) };
    let g =
        if k100 <= 66.0 { 99.470_8 * k100.ln() - 161.119_57 } else { 288.122_17 * (k100 - 60.0).powf(-0.075_514_85) };
    let b = if k100 >= 66.0 {
        255.0
    } else if k100 <= 19.0 {
        0.0
    } else {
        138.517_73 * (k100 - 10.0).ln() - 305.044_8
    };
    let lin = |c: f32| (c.clamp(0.0, 255.0) / 255.0).powf(2.2);
    let col = v3(lin(r), lin(g), lin(b));
    // gas below ~1250 K barely shows; above it brightness climbs steeply, so flames have edges, not a haze
    let glow = smoothstep(0.4, 0.95, t);
    col * ((k / 2000.0).powi(6) * glow * glow)
}

/// Interleaved gradient noise (Jimenez 2014): a per-pixel offset in [0, 1) that leaves no visible pattern,
/// used to start each ray at a different point inside its first step.
#[inline]
pub fn ign(x: usize, y: usize) -> f32 {
    let f = 0.067_110_56 * x as f32 + 0.005_837_15 * y as f32;
    (52.982_918 * (f - f.floor())).fract()
}

/// A stable per-fire seed from its name.
pub fn seed_of(name: &str) -> u32 {
    name.bytes().fold(0x811c_9dc5u32, |h, b| hash2(h, b as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> FireCfg {
        FireCfg {
            name: "t".into(),
            pos: Track::fixed(V3::ZERO),
            size: v3(0.8, 1.0, 0.4),
            res: 24,
            sources: vec![(v3(-0.25, 0.08, 0.0), v3(0.25, 0.08, 0.0), 0.08)],
            fuel: 3.0,
            burn: 6.0,
            heat: 1.6,
            expansion: 0.6,
            buoyancy: 4.0,
            vorticity: 4.0,
            cooling: 1.5,
            smoke: 0.3,
            smoke_fade: 0.6,
            soot: 6.0,
            turbulence: 2.0,
            wind: V3::ZERO,
            intensity: 3.0,
            blue: 1.0,
            light: 1.0,
            haze: 1.0,
            seed: 1,
        }
    }

    #[test]
    fn fire_burns_and_rises() {
        let c = cfg();
        let mut s = FireSim::new(&c, 0.0);
        s.advance(&c, 0.5, V3::ZERO);
        let (lo, hi) = s.active.expect("the fire is lit");
        // flames reach well above the source line and stay finite
        assert!(hi[1] as f32 * s.cell > 0.35, "flame top {}", hi[1] as f32 * s.cell);
        assert!(lo[1] <= 3);
        assert!(s.look.iter().all(|l| l.iter().all(|v| v.is_finite())));
        let power: f32 = s.lights.iter().map(|l| l.radiance.x).sum();
        assert!(power > 0.0);
    }

    #[test]
    fn projection_removes_divergence() {
        let c = FireCfg { expansion: 0.0, ..cfg() };
        let mut s = FireSim::new(&c, 0.0);
        for _ in 0..10 {
            s.step(&c);
        }
        // mean |div u| over the interior after projection, relative to the velocity scale
        let d = (s.nx, s.ny, s.nz);
        let (mut sum, mut vmax, mut n) = (0.0f32, 0.0f32, 0);
        for z in 1..s.nz - 1 {
            for y in 1..s.ny - 1 {
                for x in 1..s.nx - 1 {
                    let g = |dx, dy, dz| s.vel[clamp_ix(d, x, y, z, dx, dy, dz)];
                    let dv = 0.5
                        * (g(1, 0, 0)[0] - g(-1, 0, 0)[0] + g(0, 1, 0)[1] - g(0, -1, 0)[1] + g(0, 0, 1)[2]
                            - g(0, 0, -1)[2]);
                    sum += dv.abs();
                    n += 1;
                    let v = s.vel[x + s.nx * (y + s.ny * z)];
                    vmax = vmax.max(v[1].abs());
                }
            }
        }
        assert!(sum / n as f32 <= 0.08 * vmax.max(1.0), "mean div {} vs vmax {vmax}", sum / n as f32);
    }

    #[test]
    fn blackbody_warms_with_temperature() {
        let (a, b, c) = (blackbody(0.6), blackbody(1.0), blackbody(2.0));
        assert!(a.x < b.x && b.x < c.x);
        // cooler gas is redder
        assert!(a.y / a.x < b.y / b.x && b.y / b.x < c.y / c.x);
        assert_eq!(blackbody(0.0), V3::ZERO);
    }
}
