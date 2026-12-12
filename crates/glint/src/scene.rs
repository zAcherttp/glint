//! Scene model built from a `.glint` document, plus per-frame evaluation (animation, transforms).

use crate::geo::{self, Geo};
use crate::glintfile::{Doc, Section, Val};
use crate::math::{noise1, v3, Mat4, PI, V3};
use std::collections::HashMap;
use std::path::Path;

// ---------- animation ----------

#[derive(Clone, Debug)]
pub enum Anim {
    Sine { f: f32, amp: V3 },
    Pulse { f: f32, depth: f32 },
    Drift { f: f32, amp: V3 },
    Flicker { rate: f32, depth: f32 },
    Orbit { rps: f32, axis: V3 },
    Spin { rps: f32, axis: V3 },
    Keys(Vec<(f32, V3)>),
}

#[derive(Clone, Debug)]
pub struct Track {
    pub base: V3,
    pub anim: Option<Anim>,
    pub seed: u32,
}

impl Track {
    pub fn fixed(v: V3) -> Track {
        Track { base: v, anim: None, seed: 0 }
    }
    /// `pivot` is used by orbit.
    pub fn at(&self, t: f32, pivot: V3) -> V3 {
        let b = self.base;
        match &self.anim {
            None => b,
            Some(Anim::Sine { f, amp }) => b + *amp * (2.0 * PI * f * t).sin(),
            Some(Anim::Pulse { f, depth }) => b * (1.0 + depth * (2.0 * PI * f * t).sin()),
            Some(Anim::Drift { f, amp }) => {
                let s = self.seed;
                b + v3(
                    amp.x * noise1(t * f, s ^ 0x11),
                    amp.y * noise1(t * f, s ^ 0x22),
                    amp.z * noise1(t * f, s ^ 0x33),
                )
            }
            Some(Anim::Flicker { rate, depth }) => b * (1.0 - depth * (noise1(t * rate, self.seed) * 0.5 + 0.5)),
            Some(Anim::Orbit { rps, axis }) => pivot + (b - pivot).rotate(axis.norm(), 2.0 * PI * rps * t),
            Some(Anim::Spin { rps, axis }) => b + *axis * (360.0 * rps * t),
            Some(Anim::Keys(k)) => {
                if k.is_empty() {
                    return b;
                }
                if t <= k[0].0 {
                    return k[0].1;
                }
                for w in k.windows(2) {
                    if t <= w[1].0 {
                        let f = (t - w[0].0) / (w[1].0 - w[0].0).max(1e-6);
                        return w[0].1.lerp(w[1].1, f);
                    }
                }
                k[k.len() - 1].1
            }
        }
    }
    pub fn scalar(&self, t: f32) -> f32 {
        self.at(t, V3::ZERO).x
    }
}

fn parse_anim(v: &Val, warn: &mut Vec<String>) -> Option<Anim> {
    let Val::Call(name, a) = v else {
        warn.push("animation must be a call like sine(0.1, 1 0 0)".into());
        return None;
    };
    let n = |i: usize, d: f32| a.get(i).and_then(Val::num).unwrap_or(d);
    let vv = |i: usize, d: V3| a.get(i).and_then(Val::vec3).unwrap_or(d);
    Some(match name.as_str() {
        "sine" => Anim::Sine { f: n(0, 0.1), amp: vv(1, V3::ONE) },
        "pulse" => Anim::Pulse { f: n(0, 0.2), depth: n(1, 0.2) },
        "drift" => Anim::Drift { f: n(0, 0.05), amp: vv(1, V3::splat(0.1)) },
        "flicker" => Anim::Flicker { rate: n(0, 8.0), depth: n(1, 0.3) },
        "orbit" => Anim::Orbit { rps: n(0, 0.02), axis: vv(1, V3::Y) },
        "spin" => Anim::Spin { rps: n(0, 0.05), axis: vv(1, V3::Y) },
        "keys" => {
            let mut keys = Vec::new();
            for arg in a {
                if let Val::Vec(x) = arg {
                    let val = match x.len() {
                        2 => V3::splat(x[1]),
                        n if n >= 4 => v3(x[1], x[2], x[3]),
                        _ => continue,
                    };
                    keys.push((x[0], val));
                }
            }
            Anim::Keys(keys)
        }
        other => {
            warn.push(format!("unknown animation `{other}`"));
            return None;
        }
    })
}

fn track(sec: &Section, key: &str, d: V3, seed: u32, warn: &mut Vec<String>) -> Track {
    let base = sec.get(key).and_then(|v| v.color()).unwrap_or(d);
    let anim = sec.get(&format!("{key}.anim")).and_then(|v| parse_anim(v, warn));
    Track { base, anim, seed }
}

fn track1(sec: &Section, key: &str, d: f32, seed: u32, warn: &mut Vec<String>) -> Track {
    let base = sec.get(key).and_then(Val::num).map(V3::splat).unwrap_or(V3::splat(d));
    let anim = sec.get(&format!("{key}.anim")).and_then(|v| parse_anim(v, warn));
    Track { base, anim, seed }
}

// ---------- scene types ----------

/// A decoded image for the `image` pattern: linear RGB, rows top to bottom.
#[derive(Clone)]
pub struct Texture {
    pub w: usize,
    pub h: usize,
    pub px: Vec<V3>,
}

impl std::fmt::Debug for Texture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Texture({}x{})", self.w, self.h)
    }
}

impl Texture {
    /// Load a PNG or JPEG (sRGB) as linear RGB; alpha is dropped.
    pub fn load(path: &Path) -> Result<Texture, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Texture::decode(&bytes).map_err(|e| format!("{}: {e}", path.display()))
    }
    /// Decode PNG or JPEG bytes (sniffed from the signature).
    pub fn decode(bytes: &[u8]) -> Result<Texture, String> {
        Texture::decode_as(bytes, true)
    }
    /// Decode with (`srgb`) or without the sRGB-to-linear conversion; data maps such as roughness are linear.
    pub fn decode_as(bytes: &[u8], srgb: bool) -> Result<Texture, String> {
        let img = if crate::jpeg::is_jpeg(bytes) { crate::jpeg::decode(bytes)? } else { crate::png::decode(bytes)? };
        Ok(if srgb { Texture::from_rgba(&img) } else { Texture::from_rgba_linear(&img) })
    }
    /// Raw 0..1 values, no colour conversion.
    pub fn from_rgba_linear(img: &crate::png::Rgba) -> Texture {
        let px = img.px.iter().map(|p| v3(p[0] as f32, p[1] as f32, p[2] as f32) * (1.0 / 255.0)).collect();
        Texture { w: img.w, h: img.h, px }
    }
    /// Convert decoded sRGB pixels to a linear texture.
    pub fn from_rgba(img: &crate::png::Rgba) -> Texture {
        let lut: Vec<f32> = (0..256).map(|i| crate::math::srgb_to_linear(i as f32 / 255.0)).collect();
        let px = img.px.iter().map(|p| v3(lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize])).collect();
        Texture { w: img.w, h: img.h, px }
    }
    /// Bilinear sample, repeating; one unit of `u` / `v` spans the image once (`v` runs down).
    pub fn sample(&self, u: f32, v: f32) -> V3 {
        let (x, y) = (u * self.w as f32 - 0.5, v * self.h as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let wrap = |i: f32, n: usize| (i as i64).rem_euclid(n as i64) as usize;
        let (xa, xb, ya, yb) = (wrap(x0, self.w), wrap(x0 + 1.0, self.w), wrap(y0, self.h), wrap(y0 + 1.0, self.h));
        let at = |x: usize, y: usize| self.px[y * self.w + x];
        at(xa, ya).lerp(at(xb, ya), fx).lerp(at(xa, yb).lerp(at(xb, yb), fx), fy)
    }
}

#[derive(Clone, Debug)]
pub enum Pattern {
    None,
    Checker(f32),
    Stripes {
        scale: f32,
        axis: usize,
    },
    Noise {
        scale: f32,
        amount: f32,
    },
    Diamonds {
        scale: f32,
        color2: V3,
    },
    /// running-bond bricks on the object XY plane: brick width, height, mortar colour
    Bricks {
        w: f32,
        h: f32,
        mortar: V3,
    },
    /// wet patches: noise above a threshold turns smooth and darker (cover = wet fraction, 0..1)
    Puddles {
        scale: f32,
        cover: f32,
    },
    /// banded colour along an axis (0-2 = x/y/z, 3 = radius in XZ), wobbled by noise: gas giants, rings, wood
    Bands {
        axis: usize,
        scale: f32,
        color2: V3,
        turb: f32,
    },
    /// animated water caustics on the object XZ plane, added as light: scale, speed, colour (x strength)
    Caustics {
        scale: f32,
        speed: f32,
        color: V3,
    },
    /// noise blotches of a second colour (koi markings, lichen): scale, cover 0..1, colour
    Spots {
        scale: f32,
        cover: f32,
        color2: V3,
    },
    /// a PNG projected along an axis onto the object (`axis` 0-2 = x/y/z), repeating every `scale` units,
    /// multiplying the base colour
    Image {
        tex: std::sync::Arc<Texture>,
        axis: usize,
        scale: f32,
    },
    /// aurora-style emission on a sheet: animated vertical rays along object x, a bright lower edge fading up
    /// object z over `height` to nothing at the top (pair with a thin `sweep` sheet and a black base)
    Curtain {
        scale: f32,
        speed: f32,
        height: f32,
    },
    /// glowing cracks in charred wood: ridged noise above a threshold emits `color`, breathing over time
    Embers {
        scale: f32,
        speed: f32,
        color: V3,
    },
    WaveLine {
        axis: usize,
        freq: f32,
        amp: f32,
        width: f32,
        color2: V3,
        offset: f32,
    },
}

#[derive(Clone, Debug)]
pub struct Material {
    pub name: String,
    pub base: V3,
    pub metallic: f32,
    pub roughness: f32,
    pub emissive: V3,
    pub strength: Track,
    pub pattern: Pattern,
    /// 0 = opaque; > 0 = thin glass passing this fraction of the light behind it (tinted by `base`)
    pub transmission: f32,
    /// textures sampled with the mesh's UVs (from glTF)
    pub maps: Maps,
}

/// glTF texture slots, sampled with the mesh's UVs. Factors (`base`, `metallic`, ...) multiply them.
#[derive(Clone, Debug, Default)]
pub struct Maps {
    /// base colour (sRGB)
    pub base: Option<std::sync::Arc<Texture>>,
    /// metallic-roughness (linear): green = roughness, blue = metallic
    pub mr: Option<std::sync::Arc<Texture>>,
    /// emissive colour (sRGB)
    pub emissive: Option<std::sync::Arc<Texture>>,
    /// tangent-space normal map (linear, glTF convention: +x along u, +y towards the image top)
    pub normal: Option<std::sync::Arc<Texture>>,
    /// strength of `normal` (glTF `normalTexture.scale`)
    pub normal_scale: f32,
}

impl Material {
    fn default_grey() -> Material {
        Material {
            name: "default".into(),
            base: V3::splat(0.6),
            metallic: 0.0,
            roughness: 0.6,
            emissive: V3::ZERO,
            strength: Track::fixed(V3::ONE),
            pattern: Pattern::None,
            transmission: 0.0,
            maps: Maps::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub parent: Option<usize>,
    pub pos: Track,
    pub rot: Track,
    pub scale: Track,
    pub geo: usize,
    pub material: usize,
    /// scene material per model part (glTF materials); empty = `material` for every triangle
    pub part_mats: Vec<usize>,
    pub visible: bool,
    pub cast_shadow: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LightKind {
    Directional,
    Point,
    Spot,
    Softbox,
}

#[derive(Clone, Debug)]
pub struct Light {
    pub kind: LightKind,
    pub pos: Track,
    pub dir: V3,
    pub target: V3,
    pub color: V3,
    pub intensity: Track,
    pub range: f32,
    pub size: (f32, f32),
    pub shadow: bool,
    pub cone: f32,
    pub axis: Option<V3>,
}

#[derive(Clone, Debug)]
pub struct Camera {
    pub fov: f32,
    pub eye: Track,
    pub target: Track,
    pub up: V3,
    pub near: f32,
    pub far: f32,
    /// depth of field: blur radius in pixels (per 100 px of image height) for objects at infinity; 0 = off
    pub aperture: f32,
    /// focus distance along the view axis; None = distance to the target
    pub focus: Option<f32>,
}

#[derive(Clone, Debug)]
pub enum Emitter {
    Point(V3),
    Node(usize),
    Box(V3, V3),
}

#[derive(Clone, Debug)]
pub struct ParticleCfg {
    pub emitter: Emitter,
    pub rate: f32,
    pub life: f32,
    pub velocity: V3,
    pub spread: f32,
    pub gravity: V3,
    pub drag: f32,
    pub size: usize,
    /// draw a streak back along the velocity, this many seconds long (0 = dots)
    pub stretch: f32,
    pub c0: V3,
    pub c1: V3,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Half,
    /// 2x2 quadrant blocks, two colours per cell fitted to the four pixels
    Quad,
    Braille,
    Halftone,
    Ascii,
    /// ASCII picked by shape: six sampling circles per cell matched against the glyphs' own coverage
    Shape,
    /// real pixels through the sixel graphics protocol
    Sixel,
    /// real pixels through the kitty graphics protocol
    Kitty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColorDepth {
    True,
    C256,
    C16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tonemap {
    Agx,
    Aces,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dither {
    Bayer,
    Halftone,
    None,
}

#[derive(Clone, Debug)]
pub struct RenderCfg {
    pub mode: Mode,
    pub color: ColorDepth,
    pub fps: f32,
    pub scale: Option<f32>, // None = auto
    pub exposure: f32,
    pub tonemap: Tonemap,
    pub bloom: f32,
    pub bloom_threshold: f32,
    pub ao: f32,
    pub ao_radius: f32,
    pub gi: f32,
    /// screen-space reflection strength (0 = off) and max ray length in world units
    pub ssr: f32,
    pub ssr_dist: f32,
    /// screen-space contact shadow ray length in world units (0 = off): fine shadows the shadow map misses
    pub contact_shadows: f32,
    pub taa: bool,
    pub dither: Dither,
    pub halftone_angle: f32,
    pub halftone_cell: f32,
    pub contrast: f32,
    pub saturation: f32,
    /// split-tone colour grade: multipliers weighted toward shadows, mids and highlights (white = neutral)
    pub tint: [V3; 3],
    pub lift: f32,
    pub gain: f32,
    pub vignette: f32,
    pub grain: f32,
    pub levels: f32,
    /// ASCII-mode characters, darkest (usually a space) to brightest
    pub ramp: Vec<char>,
    /// shape mode: exponent that crushes a cell's darker circles relative to its brightest (1 = off)
    pub shape_contrast: f32,
    /// shape mode: exponent for the directional step against light just outside the cell (1 = off)
    pub shape_edges: f32,
    /// shape mode: a cell whose circles differ by less than this fraction of the brightest uses `ramp`
    pub shape_flat: f32,
    /// motion blur: shutter as a fraction of the frame interval (0 = off, 0.5 = a 180-degree shutter)
    pub motion_blur: f32,
    /// anamorphic streaks: horizontal smears of the brightest light (0 = off)
    pub streaks: f32,
    /// lens ghosts: bright light mirrored through the frame centre with colour fringes (0 = off)
    pub flare: f32,
    /// chromatic aberration: red / blue split towards the frame edge, in pixels at the corners (0 = off)
    pub chroma: f32,
}

#[derive(Clone, Debug)]
pub struct Env {
    pub background: V3,
    pub sky_top: V3,
    pub sky_horizon: V3,
    pub ground: V3,
    pub ambient: f32,
    pub fog: V3,
    pub fog_density: f32,
    pub volume: Volume,
    /// draw the sky gradient (and sun discs) behind everything instead of the flat background
    pub sky_background: bool,
}

impl Env {
    pub fn sky_raw(&self, d: V3) -> V3 {
        let y = d.y.clamp(-1.0, 1.0);
        if y >= 0.0 {
            self.sky_horizon.lerp(self.sky_top, y.sqrt())
        } else {
            self.sky_horizon.lerp(self.ground, (-y).sqrt())
        }
    }
    pub fn sky(&self, d: V3) -> V3 {
        let y = d.y.clamp(-1.0, 1.0);
        let c = if y >= 0.0 {
            self.sky_horizon.lerp(self.sky_top, y.sqrt())
        } else {
            self.sky_horizon.lerp(self.ground, (-y).sqrt())
        };
        c * self.ambient
    }
}

#[derive(Clone, Debug)]
pub struct Scene {
    pub name: String,
    pub description: String,
    pub render: RenderCfg,
    pub env: Env,
    pub camera: Camera,
    pub materials: Vec<Material>,
    pub geos: Vec<Geo>,
    pub nodes: Vec<Node>,
    pub lights: Vec<Light>,
    pub particles: Vec<ParticleCfg>,
    pub sdfs: Vec<Sdf>,
    /// simulated fires (`[fire NAME]`), see [`crate::fire`]
    pub fires: Vec<crate::fire::FireCfg>,
    pub warnings: Vec<String>,
}

fn axis_of(v: Option<&Val>) -> usize {
    match v.and_then(Val::word) {
        Some("y") => 1,
        Some("z") => 2,
        _ => 0,
    }
}

fn parse_pattern(v: &Val, dir: &Path, warn: &mut Vec<String>) -> Pattern {
    let Val::Call(name, a) = v else { return Pattern::None };
    let n = |i: usize, d: f32| a.get(i).and_then(Val::num).unwrap_or(d);
    let c = |i: usize, d: V3| a.get(i).and_then(Val::color).unwrap_or(d);
    match name.as_str() {
        "checker" => Pattern::Checker(n(0, 1.0)),
        "stripes" => Pattern::Stripes { scale: n(0, 0.1), axis: axis_of(a.get(1)) },
        "noise" => Pattern::Noise { scale: n(0, 0.1), amount: n(1, 0.3) },
        "diamonds" => Pattern::Diamonds { scale: n(0, 0.05), color2: c(1, V3::splat(0.2)) },
        "bands" => Pattern::Bands {
            axis: match a.first().and_then(Val::word) {
                Some("r") => 3,
                _ => axis_of(a.first()),
            },
            scale: n(1, 0.1),
            color2: c(2, V3::splat(0.2)),
            turb: n(3, 0.3),
        },
        "embers" => Pattern::Embers { scale: n(0, 0.06).max(1e-3), speed: n(1, 0.5), color: c(2, v3(1.0, 0.3, 0.05)) },
        "caustics" => Pattern::Caustics { scale: n(0, 0.5), speed: n(1, 0.5), color: c(2, V3::splat(0.6)) },
        "spots" => Pattern::Spots { scale: n(0, 0.1), cover: n(1, 0.4), color2: c(2, V3::ONE) },
        "puddles" => Pattern::Puddles { scale: n(0, 0.6), cover: n(1, 0.4) },
        "bricks" => Pattern::Bricks { w: n(0, 0.24), h: n(1, 0.08), mortar: c(2, V3::splat(0.05)) },
        "image" => match a.first() {
            Some(Val::Str(file)) => match Texture::load(&dir.join(file)) {
                Ok(t) => Pattern::Image {
                    tex: std::sync::Arc::new(t),
                    axis: match a.get(1).and_then(Val::word) {
                        Some("x") => 0,
                        Some("y") => 1,
                        _ => 2,
                    },
                    scale: n(2, 1.0).max(1e-4),
                },
                Err(e) => {
                    warn.push(format!("pattern image: {e}"));
                    Pattern::None
                }
            },
            _ => {
                warn.push("pattern image needs a file: image(\"wood.png\", z, 1.0)".into());
                Pattern::None
            }
        },
        "curtain" => Pattern::Curtain { scale: n(0, 1.0).max(1e-3), speed: n(1, 0.3), height: n(2, 1.0).max(1e-3) },
        "wave_line" => Pattern::WaveLine {
            axis: axis_of(a.first()),
            freq: n(1, 8.0),
            amp: n(2, 0.005),
            width: n(3, 0.002),
            color2: c(4, V3::ONE),
            offset: n(5, 0.0),
        },
        other => {
            warn.push(format!("unknown pattern `{other}`"));
            Pattern::None
        }
    }
}

pub fn build(doc: &Doc, dir: &Path) -> Scene {
    let mut warn = Vec::new();
    let empty = Section { kind: String::new(), name: String::new(), line: 0, pairs: Vec::new() };
    let pre = doc.first("preset").unwrap_or(&empty);
    let r = doc.first("render").unwrap_or(&empty);
    let e = doc.first("environment").unwrap_or(&empty);
    let c = doc.first("camera").unwrap_or(&empty);

    let mode = match r.w("mode", "half") {
        "braille" => Mode::Braille,
        "halftone" => Mode::Halftone,
        "ascii" => Mode::Ascii,
        "shape" => Mode::Shape,
        "sixel" => Mode::Sixel,
        "kitty" => Mode::Kitty,
        "half" => Mode::Half,
        "quad" => Mode::Quad,
        other => {
            warn.push(format!("unknown mode `{other}`, using half"));
            Mode::Half
        }
    };
    let render = RenderCfg {
        mode,
        color: match r.w("color", "truecolor") {
            "256" => ColorDepth::C256,
            "16" => ColorDepth::C16,
            _ => ColorDepth::True,
        },
        fps: r.f("fps", 30.0),
        scale: r.get("scale").and_then(Val::num),
        exposure: r.f("exposure", 1.0),
        tonemap: match r.w("tonemap", "agx") {
            "aces" => Tonemap::Aces,
            "none" => Tonemap::None,
            _ => Tonemap::Agx,
        },
        bloom: r.f("bloom", 0.3),
        bloom_threshold: r.f("bloom_threshold", 1.0),
        ao: r.f("ao", 0.8),
        ao_radius: r.f("ao_radius", 0.3),
        gi: r.f("gi", 0.5),
        ssr: r.f("ssr", 0.0),
        ssr_dist: r.f("ssr_dist", 3.0),
        contact_shadows: r.f("contact_shadows", 0.0),
        taa: r.b("taa", true),
        dither: match r.w("dither", "bayer") {
            "halftone" => Dither::Halftone,
            "none" => Dither::None,
            _ => Dither::Bayer,
        },
        halftone_angle: r.f("halftone_angle", 45.0),
        halftone_cell: r.f("halftone_cell", 4.0),
        contrast: r.f("contrast", 1.0),
        saturation: r.f("saturation", 1.0),
        tint: [r.c("tint_shadows", V3::ONE), r.c("tint_mids", V3::ONE), r.c("tint_highlights", V3::ONE)],
        lift: r.f("lift", 0.0),
        gain: r.f("gain", 1.0),
        vignette: r.f("vignette", 0.2),
        grain: r.f("grain", 0.0),
        levels: r.f("levels", 0.0),
        ramp: match r.get("ramp") {
            Some(crate::glintfile::Val::Str(s)) => crate::glyph::ramp_literal(s),
            _ => None,
        }
        .unwrap_or_else(|| crate::glyph::ramp(r.w("ramp", "standard"))),
        shape_contrast: r.f("shape_contrast", 2.0).clamp(1.0, 8.0),
        shape_edges: r.f("shape_edges", 2.0).clamp(1.0, 8.0),
        shape_flat: r.f("shape_flat", 0.25).clamp(0.0, 1.0),
        motion_blur: r.f("motion_blur", 0.0).clamp(0.0, 2.0),
        streaks: r.f("streaks", 0.0).max(0.0),
        flare: r.f("flare", 0.0).max(0.0),
        chroma: r.f("chroma", 0.0).clamp(0.0, 8.0),
    };

    let bg = e.c("background", V3::splat(0.003));
    let env = Env {
        background: bg,
        sky_top: e.c("sky_top", v3(0.3, 0.4, 0.6)),
        sky_horizon: e.c("sky_horizon", v3(0.2, 0.2, 0.25)),
        ground: e.c("ground", V3::splat(0.05)),
        ambient: e.f("ambient", 0.3),
        fog: e.c("fog", bg),
        fog_density: e.f("fog_density", 0.0),
        sky_background: e.b("sky_background", false),
        volume: Volume {
            density: e.f("volume_density", 0.0),
            color: e.c("volume_color", V3::ONE),
            anisotropy: e.f("volume_anisotropy", 0.5).clamp(-0.95, 0.95),
            height: e.f("volume_height", 1e4),
            falloff: e.f("volume_falloff", 1.0),
            far: e.f("volume_far", 30.0),
            steps: e.f("volume_steps", 20.0).clamp(4.0, 96.0) as usize,
        },
    };

    let camera = Camera {
        fov: c.f("fov", 40.0),
        eye: track(c, "eye", v3(0.0, 1.0, 4.0), 7, &mut warn),
        target: track(c, "target", V3::ZERO, 8, &mut warn),
        up: c.v("up", V3::Y),
        near: c.f("near", 0.05),
        far: c.f("far", 100.0),
        aperture: c.f("aperture", 0.0).max(0.0),
        focus: c.get("focus").and_then(Val::num),
    };

    let mut materials = vec![Material::default_grey()];
    let mut mat_ix: HashMap<String, usize> = HashMap::new();
    let mut geos = Vec::new();
    let mut nodes: Vec<Node> = Vec::new();
    let mut node_ix: HashMap<String, usize> = HashMap::new();
    let mut lights = Vec::new();
    let mut particles = Vec::new();
    let mut sdfs = Vec::new();
    let mut fires = Vec::new();

    for s in &doc.sections {
        // seed from the section identity, not its position: adding a section must not change how the
        // others animate (drift, flicker, metaballs)
        let seed = s
            .kind
            .bytes()
            .chain(*b":")
            .chain(s.name.bytes())
            .fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
        match s.kind.as_str() {
            "material" => {
                let m = Material {
                    name: s.name.clone(),
                    base: s.c("base", V3::splat(0.6)),
                    metallic: s.f("metallic", 0.0).clamp(0.0, 1.0),
                    roughness: s.f("roughness", 0.5).clamp(0.02, 1.0),
                    emissive: s.c("emissive", V3::ZERO),
                    strength: track1(s, "emissive_strength", 1.0, seed, &mut warn),
                    pattern: s.get("pattern").map(|p| parse_pattern(p, dir, &mut warn)).unwrap_or(Pattern::None),
                    transmission: s.f("transmission", 0.0).clamp(0.0, 1.0),
                    maps: Maps::default(),
                };
                mat_ix.insert(s.name.clone(), materials.len());
                materials.push(m);
            }
            "mesh" => {
                let g = match s.get("geometry") {
                    Some(v) => geo::build(v, dir, &mut warn),
                    None => {
                        warn.push(format!("[mesh {}] has no geometry", s.name));
                        geo::cube(0.1, 0.1, 0.1)
                    }
                };
                let mut material = match s.get("material").and_then(Val::word) {
                    Some(n) => *mat_ix.get(n).unwrap_or_else(|| {
                        warn.push(format!("[mesh {}] unknown material `{n}`", s.name));
                        &0
                    }),
                    None => 0,
                };
                // a model's own materials apply unless the section names one
                let mut part_mats = Vec::new();
                if s.get("material").is_none() {
                    for p in &g.parts {
                        part_mats.push(materials.len());
                        materials.push(Material {
                            name: format!("{}:{}", s.name, p.name),
                            base: p.base,
                            metallic: p.metallic,
                            roughness: p.roughness,
                            emissive: p.emissive,
                            maps: p.maps.clone(),
                            ..Material::default_grey()
                        });
                    }
                    if let Some(&m0) = part_mats.first() {
                        material = m0;
                    }
                }
                let parent = match s.get("parent").and_then(Val::word) {
                    Some(p) => {
                        let ix = node_ix.get(p).copied();
                        if ix.is_none() {
                            warn.push(format!("[mesh {}] parent `{p}` must be defined earlier", s.name));
                        }
                        ix
                    }
                    None => None,
                };
                geos.push(g);
                node_ix.insert(s.name.clone(), nodes.len());
                nodes.push(Node {
                    name: s.name.clone(),
                    parent,
                    pos: track(s, "position", V3::ZERO, seed, &mut warn),
                    rot: track(s, "rotation", V3::ZERO, seed.wrapping_add(1), &mut warn),
                    scale: track(s, "scale", V3::ONE, seed.wrapping_add(2), &mut warn),
                    geo: geos.len() - 1,
                    material,
                    part_mats,
                    visible: s.b("visible", true),
                    cast_shadow: s.b("cast_shadow", true),
                });
            }
            "light" => {
                let kind = match s.w("type", "point") {
                    "directional" => LightKind::Directional,
                    "spot" => LightKind::Spot,
                    "softbox" => LightKind::Softbox,
                    _ => LightKind::Point,
                };
                lights.push(Light {
                    kind,
                    pos: track(s, "position", v3(0.0, 3.0, 0.0), seed, &mut warn),
                    dir: s.v("direction", v3(0.0, -1.0, 0.0)).norm(),
                    target: s.v("target", V3::ZERO),
                    color: s.c("color", V3::ONE),
                    intensity: track1(s, "intensity", 1.0, seed.wrapping_add(1), &mut warn),
                    range: s.f("range", 10.0),
                    size: s.get("size").and_then(Val::vec2).unwrap_or((1.0, 1.0)),
                    shadow: s.b("shadow", false),
                    cone: s.f("angle", 30.0),
                    axis: s.get("axis").and_then(Val::vec3),
                });
            }
            "particles" => {
                let emitter = match s.get("emitter") {
                    Some(Val::Ident(n)) | Some(Val::Str(n)) => match node_ix.get(n.as_str()) {
                        Some(&i) => Emitter::Node(i),
                        None => {
                            warn.push(format!("[particles {}] unknown emitter `{n}`", s.name));
                            Emitter::Point(V3::ZERO)
                        }
                    },
                    Some(Val::Call(n, a)) if n == "box" => Emitter::Box(
                        a.first().and_then(Val::vec3).unwrap_or(V3::ZERO),
                        a.get(1).and_then(Val::vec3).unwrap_or(V3::ONE),
                    ),
                    Some(v) => Emitter::Point(v.vec3().unwrap_or(V3::ZERO)),
                    None => Emitter::Point(V3::ZERO),
                };
                particles.push(ParticleCfg {
                    emitter,
                    rate: s.f("rate", 5.0),
                    life: s.f("life", 2.0).max(0.05),
                    velocity: s.v("velocity", v3(0.0, 0.2, 0.0)),
                    spread: s.f("spread", 0.1),
                    gravity: s.v("gravity", V3::ZERO),
                    drag: s.f("drag", 0.5),
                    size: s.f("size", 1.0).max(1.0) as usize,
                    stretch: s.f("stretch", 0.0).max(0.0),
                    c0: s.c("color_start", V3::ONE),
                    c1: s.c("color_end", V3::ZERO),
                });
            }
            "sdf" => {
                let material = match s.get("material").and_then(Val::word) {
                    Some(n) => mat_ix.get(n).copied().unwrap_or_else(|| {
                        warn.push(format!("[sdf {}] unknown material `{n}`", s.name));
                        0
                    }),
                    None => 0,
                };
                let (count, radius, speed) = match s.get("shape") {
                    Some(Val::Call(n, a)) if n == "metaballs" => (
                        a.first().and_then(Val::num).unwrap_or(6.0) as usize,
                        a.get(1).and_then(Val::num).unwrap_or(0.2),
                        a.get(2).and_then(Val::num).unwrap_or(0.05),
                    ),
                    _ => {
                        warn.push(format!("[sdf {}] shape must be metaballs(count, radius, speed)", s.name));
                        (6, 0.2, 0.05)
                    }
                };
                sdfs.push(Sdf {
                    name: s.name.clone(),
                    material,
                    pos: track(s, "position", V3::ZERO, seed, &mut warn),
                    count: count.clamp(1, 32),
                    radius,
                    speed,
                    bounds: s.v("bounds", v3(0.4, 1.0, 0.4)),
                    smooth: s.f("smooth", 0.15).max(0.001),
                    pools: s.b("pools", true),
                    seed,
                });
            }
            "fire" => {
                let sources: Vec<(V3, V3, f32)> = match s.get("sources") {
                    Some(Val::List(l)) => l
                        .iter()
                        .filter(|e| e.len() >= 7)
                        .map(|e| (v3(e[0], e[1], e[2]), v3(e[3], e[4], e[5]), e[6].max(0.005)))
                        .collect(),
                    Some(_) => {
                        warn.push(format!("[fire {}] sources = [x0 y0 z0 x1 y1 z1 radius, ...]", s.name));
                        Vec::new()
                    }
                    None => vec![(v3(-0.3, 0.06, 0.0), v3(0.3, 0.06, 0.0), 0.08)],
                };
                fires.push(crate::fire::FireCfg {
                    name: s.name.clone(),
                    pos: track(s, "position", V3::ZERO, seed, &mut warn),
                    size: s.v("size", v3(1.0, 1.0, 0.5)),
                    res: s.f("resolution", 56.0).max(8.0) as usize,
                    sources,
                    fuel: s.f("fuel", 3.0).max(0.0),
                    burn: s.f("burn", 6.0).max(0.0),
                    heat: s.f("heat", 1.6),
                    expansion: s.f("expansion", 0.6),
                    buoyancy: s.f("buoyancy", 4.0),
                    vorticity: s.f("vorticity", 4.0).max(0.0),
                    cooling: s.f("cooling", 1.5).max(0.0),
                    smoke: s.f("smoke", 0.3).max(0.0),
                    smoke_fade: s.f("smoke_fade", 0.6).max(0.0),
                    soot: s.f("soot", 6.0).max(0.0),
                    turbulence: s.f("turbulence", 2.0),
                    wind: s.v("wind", V3::ZERO),
                    intensity: s.f("intensity", 3.0).max(0.0),
                    blue: s.f("blue", 1.0).max(0.0),
                    light: s.f("light", 1.0).max(0.0),
                    haze: s.f("haze", 1.0).max(0.0),
                    seed,
                });
            }
            "preset" | "render" | "environment" | "camera" => {}
            other => warn.push(format!("line {}: unknown section [{other}]", s.line)),
        }
    }

    Scene {
        name: pre.w("name", "untitled").to_string(),
        description: pre.w("description", "").to_string(),
        render,
        env,
        camera,
        materials,
        geos,
        nodes,
        lights,
        particles,
        sdfs,
        fires,
        warnings: warn,
    }
}

// ---------- per-frame evaluation ----------

#[derive(Clone, Debug)]
pub struct LightF {
    pub kind: LightKind,
    pub pos: V3,
    /// direction light travels (unit)
    pub dir: V3,
    pub radiance: V3,
    pub range: f32,
    /// softening radius for point lights (emissive proxies)
    pub soft: f32,
    pub right: V3,
    pub up: V3,
    pub half: (f32, f32),
    pub shadow: bool,
    pub cos_cone: f32,
}

#[derive(Default)]
pub struct FrameEval {
    pub world: Vec<Mat4>,
    pub strength: Vec<f32>,
    pub lights: Vec<LightF>,
    pub eye: V3,
    pub target: V3,
    pub sdfs: Vec<SdfF>,
    /// scene time this frame was evaluated at (animated patterns)
    pub t: f32,
}

impl Scene {
    /// Node world transforms at `t` into `world` (cleared first): the cheap part of [`Scene::eval`], for
    /// last frame's transforms (motion vectors) without lights, materials or SDFs.
    pub fn world_into(&self, t: f32, world: &mut Vec<Mat4>) {
        world.clear();
        for n in &self.nodes {
            let local = Mat4::trs(n.pos.at(t, V3::ZERO), n.rot.at(t, V3::ZERO), n.scale.at(t, V3::ZERO));
            let m = match n.parent {
                Some(p) => world[p],
                None => Mat4::IDENTITY,
            };
            world.push(m.mul(&local));
        }
    }

    pub fn eval(&self, t: f32) -> FrameEval {
        let mut fe = FrameEval::default();
        self.eval_into(t, &mut fe);
        fe
    }

    /// [`Scene::eval`] into `out`, reusing its buffers (the frame loop calls this: no heap traffic).
    pub fn eval_into(&self, t: f32, out: &mut FrameEval) {
        let mut world = std::mem::take(&mut out.world);
        self.world_into(t, &mut world);
        let mut strength = std::mem::take(&mut out.strength);
        strength.clear();
        strength.extend(self.materials.iter().map(|m| m.strength.scalar(t)));
        let target = self.camera.target.at(t, V3::ZERO);
        let eye = self.camera.eye.at(t, target);

        let mut lights = std::mem::take(&mut out.lights);
        lights.clear();
        for l in &self.lights {
            let pos = l.pos.at(t, V3::ZERO);
            let intensity = l.intensity.scalar(t);
            if intensity <= 0.0 {
                continue;
            }
            let dir = match l.kind {
                LightKind::Directional => l.dir,
                LightKind::Softbox | LightKind::Spot => (l.target - pos).norm(),
                LightKind::Point => V3::ZERO,
            };
            let hint = if dir.y.abs() > 0.95 { v3(0.0, 0.0, 1.0) } else { V3::Y };
            let right = match l.axis {
                Some(a) => (a - dir * a.dot(dir)).norm(),
                None => dir.cross(hint).norm(),
            };
            let up = right.cross(dir).norm();
            lights.push(LightF {
                kind: l.kind,
                pos,
                dir,
                radiance: l.color * intensity,
                range: l.range,
                soft: 0.0,
                right,
                up,
                half: (l.size.0 * 0.5, l.size.1 * 0.5),
                shadow: l.shadow,
                cos_cone: (l.cone.to_radians() * 0.5).cos(),
            });
        }
        // emissive proxies: a soft point light per emissive mesh
        for (i, n) in self.nodes.iter().enumerate() {
            let m = &self.materials[n.material];
            if !n.visible || m.emissive.max_c() <= 0.0 {
                continue;
            }
            let g = &self.geos[n.geo];
            let s = world[i].max_scale();
            let area = g.area * s * s;
            let e = m.emissive * strength[n.material];
            lights.push(LightF {
                kind: LightKind::Point,
                pos: world[i].point(g.center),
                dir: V3::ZERO,
                radiance: e * (area * 0.5),
                range: 50.0,
                soft: g.radius * s,
                right: V3::ZERO,
                up: V3::ZERO,
                half: (0.0, 0.0),
                shadow: false,
                cos_cone: -1.0,
            });
        }
        let mut sdfs = std::mem::take(&mut out.sdfs);
        sdfs.truncate(self.sdfs.len());
        for (k, s) in self.sdfs.iter().enumerate() {
            match sdfs.get_mut(k) {
                Some(f) => s.eval_into(t, f),
                None => sdfs.push(s.eval(t)),
            }
        }
        // emissive SDF fields light their surroundings too: one soft proxy per ball
        for f in &sdfs {
            let m = &self.materials[f.material];
            if m.emissive.max_c() <= 0.0 {
                continue;
            }
            let e = m.emissive * strength[f.material];
            for (c, r) in &f.balls {
                lights.push(LightF {
                    kind: LightKind::Point,
                    pos: *c,
                    dir: V3::ZERO,
                    radiance: e * (4.0 * PI * r * r * 0.25),
                    range: 50.0,
                    soft: *r,
                    right: V3::ZERO,
                    up: V3::ZERO,
                    half: (0.0, 0.0),
                    shadow: false,
                    cos_cone: -1.0,
                });
            }
        }
        *out = FrameEval { world, strength, lights, eye, target, sdfs, t };
    }
}

// ---------- builder API (code-driven screensavers) ----------

impl Material {
    pub fn new(base: V3) -> Material {
        Material { name: String::new(), base, ..Material::default_grey() }
    }
    pub fn metallic(mut self, m: f32) -> Self {
        self.metallic = m.clamp(0.0, 1.0);
        self
    }
    pub fn roughness(mut self, r: f32) -> Self {
        self.roughness = r.clamp(0.02, 1.0);
        self
    }
    pub fn emissive(mut self, color: V3, strength: f32) -> Self {
        self.emissive = color;
        self.strength = Track::fixed(V3::splat(strength));
        self
    }
    pub fn pattern(mut self, p: Pattern) -> Self {
        self.pattern = p;
        self
    }
}

impl Light {
    fn base(kind: LightKind, color: V3, intensity: f32) -> Light {
        Light {
            kind,
            pos: Track::fixed(V3::ZERO),
            dir: v3(0.0, -1.0, 0.0),
            target: V3::ZERO,
            color,
            intensity: Track::fixed(V3::splat(intensity)),
            range: 10.0,
            size: (1.0, 1.0),
            shadow: false,
            cone: 30.0,
            axis: None,
        }
    }
    /// `dir` is the direction the light travels.
    pub fn directional(dir: V3, color: V3, intensity: f32) -> Light {
        Light { dir: dir.norm(), ..Light::base(LightKind::Directional, color, intensity) }
    }
    pub fn point(pos: V3, color: V3, intensity: f32, range: f32) -> Light {
        Light { pos: Track::fixed(pos), range, ..Light::base(LightKind::Point, color, intensity) }
    }
    /// Rectangle light at `pos` facing `target`; `size` = (long, short).
    pub fn softbox(pos: V3, target: V3, size: (f32, f32), color: V3, intensity: f32) -> Light {
        Light {
            pos: Track::fixed(pos),
            target,
            size,
            shadow: true,
            ..Light::base(LightKind::Softbox, color, intensity)
        }
    }
    pub fn shadow(mut self, on: bool) -> Self {
        self.shadow = on;
        self
    }
}

impl Scene {
    /// Empty scene with engine defaults (same as an empty `.glint` file).
    pub fn new(name: &str) -> Scene {
        let mut s = build(&Doc::default(), Path::new("."));
        s.name = name.to_string();
        s
    }
    pub fn add_material(&mut self, mut m: Material) -> usize {
        if m.name.is_empty() {
            m.name = format!("m{}", self.materials.len());
        }
        self.materials.push(m);
        self.materials.len() - 1
    }
    /// Add a mesh node; returns its node index (use it to animate `nodes[i].pos/rot/scale`).
    pub fn add_mesh(&mut self, name: &str, geo: Geo, material: usize) -> usize {
        self.geos.push(geo.finish());
        self.nodes.push(Node {
            name: name.to_string(),
            parent: None,
            pos: Track::fixed(V3::ZERO),
            rot: Track::fixed(V3::ZERO),
            scale: Track::fixed(V3::ONE),
            geo: self.geos.len() - 1,
            material,
            part_mats: Vec::new(),
            visible: true,
            cast_shadow: true,
        });
        self.nodes.len() - 1
    }
    pub fn add_light(&mut self, l: Light) -> usize {
        self.lights.push(l);
        self.lights.len() - 1
    }
}

// ---------- SDF fields (ray-marched into the G-buffer) ----------

/// Animated metaball field: lava-lamp style blobs rising and sinking inside `bounds` (half extents).
#[derive(Clone, Debug)]
pub struct Sdf {
    pub name: String,
    pub material: usize,
    pub pos: Track,
    pub count: usize,
    pub radius: f32,
    pub speed: f32,
    pub bounds: V3,
    pub smooth: f32,
    /// pooled wax at the top and bottom
    pub pools: bool,
    pub seed: u32,
}

/// Per-frame evaluated field.
#[derive(Clone, Debug)]
pub struct SdfF {
    pub balls: Vec<(V3, f32)>,
    pub smooth: f32,
    pub material: usize,
    pub origin: V3,
    pub lo: V3,
    pub hi: V3,
}

impl Sdf {
    pub fn eval(&self, t: f32) -> SdfF {
        let mut f = SdfF { balls: Vec::new(), smooth: 0.0, material: 0, origin: V3::ZERO, lo: V3::ZERO, hi: V3::ZERO };
        self.eval_into(t, &mut f);
        f
    }

    /// [`Sdf::eval`] into `out`, reusing its ball list.
    pub fn eval_into(&self, t: f32, out: &mut SdfF) {
        use crate::math::{hash2, u01};
        let o = self.pos.at(t, V3::ZERO);
        let b = self.bounds;
        let mut balls = std::mem::take(&mut out.balls);
        balls.clear();
        for i in 0..self.count as u32 {
            let r = |k: u32| u01(hash2(self.seed.wrapping_add(i), k));
            let ph = r(1) * 2.0 * PI;
            let f = self.speed * (0.6 + 0.8 * r(2));
            let w = 2.0 * PI * f * t;
            // slow vertical cycle (heat up, rise, cool, sink) with gentle sideways sway
            let y = b.y * 0.85 * (w + ph).sin();
            let x = b.x * 0.55 * (w * 0.7 + ph * 1.3).sin();
            let z = b.z * 0.55 * (w * 0.5 + ph * 2.1).cos();
            let rad = self.radius * (0.6 + 0.8 * r(3));
            balls.push((o + v3(x, y, z), rad));
        }
        if self.pools {
            let pr = self.radius * 2.2;
            balls.push((o + v3(0.0, -b.y - pr * 0.55, 0.0), pr));
            balls.push((o + v3(0.0, b.y + pr * 0.55, 0.0), pr * 0.8));
        }
        let (mut lo, mut hi) = (V3::splat(f32::MAX), V3::splat(f32::MIN));
        for (c, r) in &balls {
            let e = V3::splat(*r + self.smooth);
            lo = lo.min(*c - e);
            hi = hi.max(*c + e);
        }
        *out = SdfF { balls, smooth: self.smooth, material: self.material, origin: o, lo, hi };
    }
}

impl SdfF {
    #[inline]
    pub fn dist(&self, p: V3) -> f32 {
        self.dist_of(p, self.balls.iter())
    }

    /// Distance from the balls `keep` only (indices into `balls`), see [`SdfF::near_ray`].
    pub fn dist_in(&self, p: V3, keep: &[u8]) -> f32 {
        self.dist_of(p, keep.iter().map(|&i| &self.balls[i as usize]))
    }

    #[inline]
    fn dist_of<'a>(&self, p: V3, balls: impl Iterator<Item = &'a (V3, f32)>) -> f32 {
        let k = self.smooth;
        let inv_k = 1.0 / k;
        let mut d = f32::MAX;
        for (c, r) in balls {
            let b = (p - *c).len() - r;
            if d == f32::MAX {
                d = b;
            } else {
                let h = (k - (d - b).abs()).max(0.0) * inv_k;
                d = d.min(b) - h * h * k * 0.25;
            }
        }
        d
    }

    /// Indices of the balls that can shape the surface along the ray `ro + rd t` (unit `rd`): those within
    /// r + 1.5k of the line. A farther ball is more than k away from every point of the ray, where the smooth
    /// union no longer blends it, so dropping it leaves every hit unchanged. Writes into `out`, returns the
    /// count; `None` when there are more balls than `out` holds (march all of them then).
    pub fn near_ray(&self, ro: V3, rd: V3, out: &mut [u8]) -> Option<usize> {
        if self.balls.len() > out.len() {
            return None;
        }
        let mut n = 0;
        for (i, (c, r)) in self.balls.iter().enumerate() {
            let reach = r + 1.5 * self.smooth;
            if (*c - ro).cross(rd).dot((*c - ro).cross(rd)) < reach * reach {
                out[n] = i as u8;
                n += 1;
            }
        }
        Some(n)
    }

    pub fn normal(&self, p: V3) -> V3 {
        let e = 0.0015;
        let k1 = v3(1.0, -1.0, -1.0);
        let k2 = v3(-1.0, -1.0, 1.0);
        let k3 = v3(-1.0, 1.0, -1.0);
        let k4 = v3(1.0, 1.0, 1.0);
        (k1 * self.dist(p + k1 * e)
            + k2 * self.dist(p + k2 * e)
            + k3 * self.dist(p + k3 * e)
            + k4 * self.dist(p + k4 * e))
        .norm()
    }

    /// Ray vs bounding box, returns (t0, t1).
    pub fn bounds_hit(&self, ro: V3, rd: V3) -> Option<(f32, f32)> {
        let inv = v3(1.0 / rd.x, 1.0 / rd.y, 1.0 / rd.z);
        let a = (self.lo - ro) * inv;
        let b = (self.hi - ro) * inv;
        let (n, f) = (a.min(b), a.max(b));
        let t0 = n.x.max(n.y).max(n.z).max(0.0);
        let t1 = f.x.min(f.y).min(f.z);
        (t1 > t0).then_some((t0, t1))
    }
}

/// Participating media: lit, shadowed fog (god rays). `density` 0 = off.
#[derive(Clone, Debug)]
pub struct Volume {
    pub density: f32,
    /// scattering colour (albedo of the medium)
    pub color: V3,
    /// Henyey-Greenstein g: > 0 scatters forward (bright when looking toward a light)
    pub anisotropy: f32,
    /// fog is full density below this height, thinning above it
    pub height: f32,
    pub falloff: f32,
    /// march distance for background pixels
    pub far: f32,
    pub steps: usize,
}
