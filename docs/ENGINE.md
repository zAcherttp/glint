# Engine design

Working name: **glint** (placeholder, rename freely).
Target language: **Blood** (compiler expected ~2026-12-19). This document is language-neutral on purpose;
code blocks are pseudo-code.

## 1. Goals and budgets

| Goal | Budget |
|---|---|
| Binary size | < 1 MB stripped, zero runtime deps |
| Frame time | 200x60 cells, half-block (200x120 px): <= 15 ms on one core, 30 fps |
| Memory | < 8 MB resident at 200x60; zero heap allocations per steady-state frame (`tests/alloc_count.rs`) |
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
update -> shadows (cached) -> raster (G-buffer + last-frame positions) -> SDF march -> glass raster
  -> motion vectors -> AO + GI -> SSR -> lighting -> sky -> glass composite -> volume (half res) -> TAA
  -> particles -> motion blur -> DOF -> bloom -> grade
  -> glyph -> present
```

The Rust reference implementation (`crates/glint/src/render.rs`) is the source of truth where this document
and the code disagree; the golden images in `tests/golden/` pin its output.

Internal resolution = output pixel grid x `scale` (dynamic, see 3.10).

### 3.1 Update
- `t`, `dt`; preset animation tracks (orbit, spin, bob, pulse, flicker, keyframes) evaluated to node transforms.
- Particle systems stepped (embers, dust): CPU array, drawn as screen-space sprites after lighting.

### 3.2 Raster pass -> G-buffer
Triangle rasteriser, not a ray tracer: cost scales with pixels, not with mesh complexity, so a 5k-triangle
katana costs about the same as a cube.

- Vertex stage: model -> clip, near-plane clip (Sutherland-Hodgman against w >= near). No back-face cull:
  meshes are two-sided and the shader flips normals that face away.
- Screen triangles are binned into 8-row bands in submission order; each band is one pool task, so the raster
  runs on every core and equal depths still resolve as a serial raster would.
- Edge functions at pixel centres, scalar: per row, the span where all three barycentrics can be non-negative
  is solved analytically (they are linear in x) and only that is scanned, stepping the same linear terms;
  perspective-correct barycentrics from 1/w; depth is view-space w, nearest wins.
- Visibility buffer: the raster writes only depth, triangle id and barycentrics. A parallel resolve pass then
  interpolates, once per visible pixel, world position, last-frame position, normal, object-space position
  (procedural patterns are evaluated on it, so they stick to moving meshes), UV (glTF textures) and material
  id, so overdraw costs a depth test, not a full attribute write. Surface properties
  (base, metallic, roughness, textures, patterns) are evaluated later in the lighting pass, per pixel.
- Normal maps are the exception: they are applied in the resolve, so AO, SSR and lighting all see the bumped normal.
  Per triangle, dP/du and -dP/dv (glTF's image "up") give the tangent frame; per pixel it is Gram-Schmidt
  orthogonalised against the interpolated normal and the texel (×2−1, x/y times `scale`) is mapped through it.
- Thin glass goes into a second G-buffer and is composited over the opaque result.
- Sub-pixel jitter from Halton(2,3) per frame (feeds TAA).

Textures: PNG (own inflate, every colour type and filter) and JPEG (Huffman, baseline or progressive with
successive approximation, any subsampling, libjpeg-style bilinear chroma), decoded once at load to linear RGB and sampled bilinearly with wrap. No mip
maps: TAA averages the shimmer of distant texels.

### 3.3 Shadows
- Each light with `shadow = on` gets a 512x512 orthographic depth map fitted to the casters. Maps are rebuilt
  only when a caster or the light moved (hash of transforms). Casters are binned into 16-row bands and
  rasterised in parallel (a depth minimum does not depend on order). The map is orthographic, so world ->
  (map x, map y, depth) is affine: each map keeps three rows and a lookup is 9 multiply-adds.
- Lookup: 4-tap PCF on a per-pixel rotated disc (blue-noise index + frame), so TAA resolves it into soft shadows.

### 3.4 Lighting (deferred)
- BRDF: GGX specular + Lambert diffuse, Schlick Fresnel, metallic/roughness workflow (matches glTF).
  Point and spot lights use a closed form: with H = v + l, |H|^2 = 2 + 2 v.l, n.h = (n.v + n.l) / |H| and
  v.h = |H| / 2, so no half vector is normalised; the sphere-light renormalisation (alpha / alpha')^2 cancels
  alpha'^2 in D, and diffuse and specular share one reciprocal with the distance falloff.
- Lights: directional, point, spot, **softbox** (a rectangle light). Softbox specular uses the
  "representative point" trick (closest point on the rectangle to the reflection ray) so polished metal shows a
  long streak highlight. That streak is the main look of the katana. Point and spot lights with a `soft` radius
  treat the light as a sphere (Karis): roughness is widened by radius/(2·distance) and the lobe renormalised, so
  close glossy highlights grow instead of shrinking to a hot pixel.
- **Emissive proxies:** every emissive mesh automatically gets a point light at its centroid,
  colour = emissive x strength x area factor, no shadow. Cheap way for a glowing part to light its surroundings
  (the red collar tinting the blade).
- Environment: analytic, no cubemaps. Ambient = L1 spherical harmonics (4 coefficients) built from the preset's
  sky colours; specular ambient = the same SH sampled along the reflection vector, blurred by roughness.

### 3.5 Ambient occlusion
- 6 cosine-distributed samples per pixel in world space, projected into the depth buffer, re-randomised per
  pixel and frame; radius in world units. TAA accumulates them.
- AO/GI and reflections are traced at half resolution: one pixel of each 2x2 block, the block corner rotating
  every frame so TAA sees all four. A joint bilateral upsample (bilinear weights times depth agreement
  1/(1+20 dz)^2 and normal agreement (n.n')^4) brings them back to full resolution in one pass for both.
  4x fewer rays; the traced pixel's depth and normal are kept beside each half-res sample.

### 3.6 Global illumination: one screen-space bounce + emissive proxies
- Reuse the AO samples: where a sample is occluded by a surface, gather that surface's lit colour from the
  **previous frame's** lit buffer (reprojected). Weighted by cosine and visibility. That gives colour bleeding.
- Off-screen fallback: SH ambient x AO.
- Emissive proxies (3.4) cover the "glowing object lights the scene" case that SSGI misses.
- Clamp per-sample luminance to kill fireflies.

### 3.7 Temporal anti-aliasing / accumulation
- Reproject each pixel's **last-frame world position** (the mesh evaluated one frame back, carried through the
  rasteriser like any attribute) with the previous view-projection, so moving meshes reproject onto themselves
  instead of smearing; static geometry and SDFs use their current position.
- Variance clip in YCoCg: history is clipped toward the centre of a mean +- 1.25 sigma box (inside the 3x3
  min/max), which keeps hue and stops ghosting.
- Blend factor 0.1, rising to 0.35 where the history had to move. Resets on resize.
- This is what turns 1-sample AO, GI and shadows into smooth results.

### 3.8 Particles
Screen-space additive sprites (1-2 px) after TAA, before bloom, so embers glow. `stretch` draws a streak back
along the velocity (rain).

### 3.8a Screen-space reflections
For surfaces under roughness 0.6: the mirror ray, its normal tilted by a random cosine direction scaled by
roughness^2, is marched 20 quadratic steps through the depth buffer, refined by bisection, and the hit is read
from last frame's image at its reprojected position. Confidence fades at screen edges, ray end and with
roughness; the shader blends the hit over the sky reflection. TAA averages the jittered rays into glossy blur.

### 3.8b Contact shadows
With `contact_shadows = L`, every shadow-mapped light that the map says is visible also marches 8 jittered
steps of a ray of length L toward the light through the depth buffer. A hit (the buffer is in front of the
ray by more than a depth-relative bias and less than L/2) darkens by t², so shadows fade along the ray.
It recovers the seating and crevice shadows a 512² map loses over a large scene.

### 3.8c Implicit surfaces, glass, sky, volume
- SDF metaballs are ray-marched (sphere tracing inside their bounding box) and written into the same G-buffer,
  so they get every lighting effect.
- Thin glass (`transmission`) has its own G-buffer; after lighting it is composited over what is behind it
  (tint, Fresnel reflection of the sky).
- `sky_background` draws the analytic sky with sun discs behind the scene.
- Volumetric light: height fog marched from the eye, shadow maps tested per step, Henyey-Greenstein phase. Done at
  half resolution (one pixel of each 2x2 block, rotating per frame) and upsampled with depth-aware bilinear weights.

### 3.8d Fire
`[fire]` runs a small Eulerian combustion solver (`fire.rs`) on a collocated grid in cell units, fixed steps of
1/30 s (at most 3 per frame, so a stall cannot snowball), each pass parallel over z-slabs:
1. advection: velocity semi-Lagrangian; temperature, soot and fuel MacCormack (forward trace, backward trace of
   the result, half the round-trip error added back, clamped to the 8 source cells so it cannot overshoot);
2. combustion: fuel fed along the `sources` with a supply that flickers in space and time (separate tongues);
   above ignition it burns at a fixed rate into heat and soot, and the burnt gas expands (a divergence source in
   the pressure solve, after Nguyen, Fedkiw and Jensen 2002); dT/dt = -c T⁴ integrated exactly, plus a linear
   mixing loss, so the core stays hot and the tips end;
3. forces: buoyancy, soot weight, wind, a swirl in hot gas only, vorticity confinement (Fedkiw, Stam and Jensen
   2001);
4. projection: Jacobi, warm-started from the last step's pressure; interior cells take a branch-free 7-point
   stencil, boundary rows apply solid (Neumann) and open (p = 0) sides.

The renderer reads a per-cell look (blackbody colour of the temperature through a 512-entry table of Helland's
fit, brightness rising ~T⁶ above a glow point; a faint blue where fuel is burning; soot extinction) and, after
TAA, marches each pixel's ray through the box of active cells up to the visible surface: emission added, soot
absorbing, the background fetched from a heat-shimmer offset. Light reaches the scene through three short-ranged
point lights at the heat-weighted centres of the flames' thirds (firebox, hearth) and one spot just in front of
the opening with a cone narrower than a half space, so nothing behind the opening is reachable and light cannot
leak through walls without a shadow map. The solver pre-rolls 1.5 s when created; it allocates nothing after.

### 3.9 Post
- Motion blur (optional, `motion_blur` = shutter as a fraction of the frame): screen-space motion vectors
  (camera + mesh motion) feed McGuire et al.'s reconstruction filter: 8x8 tile max velocity, 3x3 neighbourhood
  max, 12 jittered taps along it, weighted by depth order and whether each tap's own blur reaches the pixel.
- Depth of field (optional): gather over a golden-angle disk sized by each pixel's circle of confusion;
  nearer taps only count where their own blur reaches the pixel. The 20 tap offsets are a per-frame table and
  the CoC a per-pixel buffer, so a tap is two multiply-adds and a lookup.
- Lens (optional): `streaks` run a two-way IIR along each row over a squared soft-knee bright pass (decay
  ~6% of the width, blue tint); `flare` samples a quarter-res blurred bright pass at mirrored scales through the
  centre with a small RGB scale spread. Both before bloom; `chroma` offsets R outward and B inward ∝ r² in grade.
- Bloom: the threshold rides along with the first 2x downsample, then up to 4 levels, each blurred with a
  separable [1 2 1] filter; the levels are summed at half resolution and added with one bilinear fetch per
  pixel. Every pass runs on the pool.
- Exposure, tonemap (AgX default, ACES optional), grade (contrast, saturation, split-tone tints for shadows /
  mids / highlights, lift / gain).
- Vignette, film grain (static per frame or off; grain changes every cell, which costs bandwidth).

### 3.9a Memory discipline
Every per-frame buffer lives in the renderer and is reused: G-buffer and visibility buffer, triangle and
shadow-caster lists, band bins (one flat counting-sort array), last-frame transforms, the evaluated scene
(`Scene::eval_into`), bloom levels, DoF CoC, TAA scratch, presenter output. Particle storage is reserved
for rate x lifetime up front. Once warm, a frame (render, glyphs, encode) performs no heap allocation;
`tests/alloc_count.rs` wraps the allocator and asserts zero over 20 frames of every built-in preset.

### 3.10 Dynamic resolution
Every 20 frames, compare the mean render time with the fps budget. Over 75%: first halve the AO/GI rays
(`Renderer::lite`; TAA averages away the extra noise), then step `scale` down by 0.05 (floor 0.35). Under 40%:
undo in reverse order. Presets with a fixed `scale` skip it. The glyph stage upsamples bilinearly. A still image
(no cell changed for 2 s) drops to 2 fps and sends nothing.

### 3.11 Glyph stage (the "terminal look")

| Mode | Pixels per cell | Notes |
|---|---|---|
| `half` | 1x2 | `▀` with fg = top, bg = bottom. Best colour fidelity. Default. |
| `quad` | 2x2 | quadrant blocks, 2 colours per cell picked by 2-means |
| `braille` | 2x4 | two-colour fit per cell (2-means on luma): dots carry the bright cluster, the cell background the dark one. Highest detail. |
| `halftone` | 2x4 | braille with a 45 degree clustered-dot screen threshold, which gives printed halftone dots |
| `ascii` | 1x1 | luminance ramp (`ramp`: standard, short, long, blocks or a literal), coloured fg |
| `sixel` / `kitty` | 2x4 | no glyphs: the display buffer goes out as an image. Sixel: 5-bit ordered dither, median-cut palette (256) per frame, one pass per six-row band into per-colour bit rows, run-length coded, pixels replicated to the cell size. Kitty: PNG (adaptive row filters, own hash-chain LZ77 + dynamic-Huffman deflate, ~1-2 ms at 240x140) in base64, image and placement id 1 replaced each frame, scaled to cols x rows by the terminal |
| `shape` | 2x3 | six staggered circles per cell (5 bilinear taps each) give a lightness vector; cells whose circle spread is under `shape_flat` × their max take the `ramp` character for their mean instead;
otherwise a directional step first: each circle against the max of itself and the outer points beside it (10 points just
outside the cell; the article's widened mapping) with exponent `shape_edges`; then global contrast
`v = m·(v/m)^shape_contrast` with `m` the cell's max; nearest printable glyph by squared distance to its coverage vector (per-circle normalised over all glyphs; table in `shapes.rs`, from `tools/shape_table.py`) |

Dither (`dither`, for the `levels` posterize and the ASCII ramp): 4x4 Bayer (stable over time, so the diff stays
small), the rotated clustered-dot halftone screen (`halftone_angle`, `halftone_cell`), or none.
Colour depth profiles: `truecolor`, `256` (6x6x6 cube + greys, dithered), `16`.

### 3.12 Present
- Keep the cells as displayed; emit only cells whose glyph changed or whose colour moved more than a threshold
  (3 per sRGB channel), so slow noise does not repaint the screen.
- A colour within the threshold of the current pen is drawn with the pen (fewer SGR codes in gradients); fg and
  bg share one SGR when both change.
- Block glyphs are compared by what they show, quadrant by quadrant, and a two-colour block can go out as its
  complement with the colours swapped (`▀` A over B = `▄` B over A): the encoder picks the orientation that reuses
  more of the current pen. 14-31% fewer bytes per frame in half and quadrant modes.
- Numbers are copied from a precomputed 0-255 digit table (no formatting machinery on the hot path).
- Cursor moves only when a run is skipped: relative `CSI n C` on the same row, absolute `CSI y;x H` otherwise.
- Wrap in synchronized output `ESC[?2026h ... ESC[?2026l` so the frame never tears.
- One buffered `write()` per frame, on a dedicated writer thread: the loop hands the bytes over (at most one
  frame queued, buffers recycled) and renders the next frame while the terminal drains this one; nothing at
  all when no cell changed. Frame pacing waits on terminal input
  (`poll` with the remaining frame time) so a key exits at once; a still image drops to 2 fps.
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
glint snap <preset> out.png --t 3.5   render one frame to an image (debug / thumbnails)
glint record <preset> out.gif         animated GIF of the terminal output
glint bench <preset>       render N frames offscreen, print ms per stage

flags: --fps 30 --mode half|quad|braille|halftone|ascii|shape --color truecolor|256|16
       --scale auto|0.5..1 --size 200x60 --cycle 60s --stats --seed N
```

Screensaver behaviour: any key exits (once raw input exists), `--cycle` rotates presets.

## 6. Module layout

```
platform/   term size, raw mode, write, time, signals   (only OS-touching code)
math/       vec, mat4, quat, simd helpers, noise, halton, blue noise
geo/        mesh struct, builders, OBJ loader; gltf/ glTF 2.0 loader with a minimal JSON parser
web/        (crate glint-web) C-ABI wasm module for the browser gallery in /web
png/        snapshot writer and texture reader; inflate/ DEFLATE + zlib decoder; deflate/ encoder; jpeg/ JPEG decoder (baseline + progressive)
scene/      nodes, materials, lights, camera, animation tracks, particles
fire/       combustion solver (fuel, heat, soot, velocity) and its render look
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
