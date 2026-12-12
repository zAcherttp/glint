# Engine design

Working name: **glint** (placeholder, rename freely).
Target language: **Blood** (compiler expected ~2026-12-19). This document is language-neutral on purpose;
code blocks are pseudo-code.

## 1. Goals and budgets

| Goal | Budget |
|---|---|
| Binary size | < 1 MB stripped, zero runtime deps |
| Frame time | 200x60 cells, half-block (200x120 px): <= 15 ms on one core, 30 fps |
| Memory | < 8 MB resident at 200x60 |
| Output | one `write()` per frame, only changed cells |
| No GPU | everything on CPU; terminal resolution is tiny, SIMD covers the rest |

Why CPU is enough: a full terminal is ~25k pixels. A 1080p frame is 2M. We get ~80x the per-pixel
budget a GPU game has, so effects normally "too expensive for CPU" (GTAO, SSGI, TAA, bloom) fit.

## 2. Day-one assumptions about Blood

Known from the site: native + wasm targets, no GC, `std.simd` (NEON / AVX2 / simd128), file IO
(its tools read files), effects declared with `needs { std.sys.Fs, std.sys.Env }`.

Unknown until the compiler ships, so the design must not depend on them:

| Need | Fallback if missing |
|---|---|
| Threads | single-threaded core; tile loop is written so threads drop in later |
| Raw-mode keyboard input | exit on Ctrl+C; a tiny wrapper script restores the terminal |
| Terminal size query | `$COLUMNS` / `$LINES`, then `--size 200x60` |
| C FFI | not needed for anything in phase 1 |
| PNG decoding | phase 1 uses material factors only; textures arrive in phase 3 |

Isolate all OS-touching code in one module (`platform`) so the rest is pure maths.

## 3. Frame pipeline

```
update -> raster (G-buffer) -> shadows -> lighting -> AO -> GI -> TAA -> post -> glyph -> present
```

Internal resolution = output pixel grid x `scale` (dynamic, see 3.10).

### 3.1 Update
- `t`, `dt`; preset animation tracks (orbit, spin, bob, pulse, flicker, keyframes) evaluated to node transforms.
- Particle systems stepped (embers, dust): CPU array, drawn as screen-space sprites after lighting.

### 3.2 Raster pass -> G-buffer
Triangle rasteriser, not a ray tracer: cost scales with pixels, not with mesh complexity, so a 5k-triangle
katana costs about the same as a cube.

- Vertex stage: model -> clip, back-face cull, near-plane clip.
- Binning into 8x8 tiles; edge functions evaluated 8 pixels wide with `std.simd`.
- Top-left fill rule, perspective-correct barycentrics, reverse-Z float depth.
- Per pixel writes: depth, normal (octahedral 2x16), base colour, metallic, roughness, emissive, material id.
- Sub-pixel jitter from Halton(2,3) per frame (feeds TAA).

### 3.3 Shadows
- Each light with `shadow = on` gets a 256x256 depth map, rasterised with the same depth-only path.
- Lookup: 4-tap PCF on a per-pixel rotated disc (blue-noise index + frame), so TAA resolves it into soft shadows.

### 3.4 Lighting (deferred)
- BRDF: GGX specular + Lambert diffuse, Schlick Fresnel, metallic/roughness workflow (matches glTF).
- Lights: directional, point, spot, **softbox** (a rectangle light). Softbox specular uses the
  "representative point" trick (closest point on the rectangle to the reflection ray) so polished metal shows a
  long streak highlight. That streak is the main look of the katana.
- **Emissive proxies:** every emissive mesh automatically gets a point light at its centroid,
  colour = emissive x strength x area factor, no shadow. Cheap way for a glowing part to light its surroundings
  (the red collar tinting the blade).
- Environment: analytic, no cubemaps. Ambient = L1 spherical harmonics (4 coefficients) built from the preset's
  sky colours; specular ambient = the same SH sampled along the reflection vector, blurred by roughness.

### 3.5 Ambient occlusion: GTAO-lite
- Half resolution, 2 directions x 4 steps, rotated per pixel and per frame, radius in world units.
- Output also gives a bent normal used by GI below.
- Accumulated by TAA, so 2 directions look like 16+.

### 3.6 Global illumination: one screen-space bounce + emissive proxies
- Reuse the GTAO horizon march: where a step hits a surface, gather that surface's lit colour from the
  **previous frame's** lit buffer (reprojected). Weighted by cosine and visibility. That gives colour bleeding.
- Off-screen fallback: SH ambient x AO.
- Emissive proxies (3.4) cover the "glowing object lights the scene" case that SSGI misses.
- Clamp per-sample luminance to kill fireflies.

### 3.7 Temporal anti-aliasing / accumulation
- Reproject with depth + previous view-projection.
- Neighbourhood clamp in YCoCg (3x3 min/max) to stop ghosting.
- Blend factor 0.1 (0.25 when motion is fast). Resets on resize.
- This is what turns 1-sample AO, GI and shadows into smooth results.

### 3.8 Particles
Screen-space additive sprites (1-2 px) after lighting, before bloom, so embers glow.

### 3.9 Post
- Bloom: threshold, 3-level downsample/upsample chain (tiny at this resolution).
- Exposure, tonemap (AgX default, ACES optional), grade (lift / gamma / gain, saturation, contrast).
- Vignette, film grain (static per frame or off; grain changes every cell, which costs bandwidth).

### 3.10 Dynamic resolution
Measure frame time; nudge `scale` between 0.5 and 1.0 to hold the fps target. The glyph stage upsamples bilinearly.

### 3.11 Glyph stage (the "terminal look")

| Mode | Pixels per cell | Notes |
|---|---|---|
| `half` | 1x2 | `▀` with fg = top, bg = bottom. Best colour fidelity. Default. |
| `quad` | 2x2 | quadrant blocks, 2 colours per cell picked by 2-means |
| `braille` | 2x4 | dots on/off, fg colour = mean of "on" dots. Highest detail. |
| `halftone` | 2x4 | braille with a 45 degree clustered-dot screen threshold, which gives printed halftone dots |
| `ascii` | 1x1 | luminance ramp, coloured fg |

Dither: 8x8 Bayer (stable over time, so the diff stays small) or the halftone screen.
Colour depth profiles: `truecolor`, `256` (6x6x6 cube + greys, dithered), `16`.

### 3.12 Present
- Keep last frame's cells `{glyph, fg, bg}`; emit only cells whose colour moved more than a threshold
  (default ΔE about 2 in OKLab), so slow noise does not repaint the screen.
- Cursor jumps only when a run is skipped; SGR state cached (no repeat colour codes).
- Wrap in synchronized output `ESC[?2026h ... ESC[?2026l` so the frame never tears.
- One buffered `write()` per frame; frame pacing by sleep to the target fps.
- Startup: alt screen `ESC[?1049h`, hide cursor `ESC[?25l`. Exit restores both, also on panic and Ctrl+C.

## 4. Public API (three.js-shaped)

Two tiers. Most people only ever touch tier 1.

### Tier 1: preset files (no code)
A `.glint` file + models. See [PRESET_FORMAT.md](PRESET_FORMAT.md).

### Tier 2: code plugins

```
// pseudo-code; real syntax once Blood ships
import glint

fn init(e: &mut glint.Engine) -> glint.Scene {
    let s = glint.Scene.new()
    s.background = rgb(0.04, 0.045, 0.05)

    let mat = glint.Material { base: rgb(0.8, 0.8, 0.85), metallic: 1.0, roughness: 0.2 }
    let ring = s.add(glint.Mesh.new(glint.geo.torus(1.0, 0.25, 64, 16), mat))

    s.add(glint.Light.softbox { pos: v3(2, 3, 1), size: v2(4, 0.3), color: white, intensity: 6 })
    s.camera = glint.Camera.perspective { fov: 35, eye: v3(0, 1, 5), target: v3(0, 0, 0) }
    s.user["ring"] = ring
    s
}

fn update(s: &mut glint.Scene, t: f32, dt: f32) {
    s.node(s.user["ring"]).rotation = quat.from_euler(t * 0.3, t * 0.2, 0)
}
```

Core types: `Engine`, `Scene`, `Node` (transform + children), `Mesh` (`Geometry` + `Material`), `Material`, `Light`,
`Camera`, `Particles`, `Settings`.

Built-in geometry builders, so presets need no model files:
`box, sphere, torus, cylinder, cone, plane, capsule, lathe(profile), extrude(profile, path)` and
`sweep(profile, curve, twist)`. `extrude` plus `sweep` are enough to build a katana procedurally.

## 5. CLI

```
glint                      run the default preset (or cycle all)
glint run <preset>         run a preset by name or path
glint list                 list built-in + user presets (~/.config/glint/presets)
glint new <name>           scaffold a preset folder
glint snap <preset> out.ppm --t 3.5   render one frame to an image (debug / thumbnails)
glint bench <preset>       render N frames offscreen, print ms per stage

flags: --fps 30 --mode half|quad|braille|halftone|ascii --color truecolor|256|16
       --scale auto|0.5..1 --size 200x60 --cycle 60s --stats --seed N
```

Screensaver behaviour: any key exits (once raw input exists), `--cycle` rotates presets.

## 6. Module layout

```
platform/   term size, raw mode, write, time, signals   (only OS-touching code)
math/       vec, mat4, quat, simd helpers, noise, halton, blue noise
geo/        mesh struct, builders, obj loader, (later) glb loader
scene/      nodes, materials, lights, camera, animation tracks, particles
render/     raster, shadow, light, ao, gi, taa, post
glyph/      modes, dither, colour quantise
present/    cell diff, ansi encoder, frame pacing
preset/     .glint parser -> scene
cli/        args, commands
```

## 7. Phases

1. **Core path:** platform, maths, raster, Lambert + one directional light, `half` mode, diff present, `.glint`
   parser, builders. Proves the language and the terminal loop.
2. **Look:** GGX, softbox, shadows, GTAO, TAA, bloom, tonemap, halftone/braille modes, particles, katana preset.
3. **Content:** OBJ then GLB loader, textures (needs PNG inflate), SSGI, dynamic resolution, `snap`/`bench`.
4. **Ecosystem:** plugin API frozen, `glint new`, preset cycling, docs and gallery.

## 8. Open questions for when the compiler lands
- Threads and `std.simd` lane widths available on Windows x86_64?
- How effects (`needs { ... }`) compose for a plugin API: can a preset plugin be denied `Fs`/`Net`?
  That would make third-party screensavers safe by construction, which is a strong selling point.
- WASM target: the same engine could render to a web page `<pre>` for a gallery site.
