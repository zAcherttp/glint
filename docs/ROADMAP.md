# Roadmap

The Rust workspace is the **reference implementation**. When the Blood compiler ships, the engine moves to Blood;
the golden images in `tests/golden/` are the conformance suite the port must match.

Status key: done, next, later.

## v0.1 — prototype (done)
- CPU raster G-buffer, near-plane clipping, TAA jitter
- GGX + Lambert, directional / point / spot / softbox lights, emissive proxy lights
- Shadow maps with rotated PCF, SSAO, one-bounce SSGI from the previous frame
- TAA with reprojection + YCoCg clamp, particles, bloom, AgX / ACES, grade, vignette
- Glyph modes: half-block (+ brightness dither `levels`), quadrant, braille, halftone, ASCII (named or literal ramps),
  shape-matched ASCII (`shape`); truecolor / 256 / 16
- Diff presenter with synchronized output, dynamic resolution
- `.glint` preset format, builders (box, sphere, torus, cylinder, cone, plane, capsule, lathe, extrude, sweep), OBJ
- CLI: run, list, new, snap, bench; presets `katana`, `orbs`

## v0.2 — repo + engine as a library (done in this pass)
- Workspace: `glintfx` (engine lib) + `glint-cli` (binary `glint`)
- Builder API + `Saver` trait for code-driven screensavers, `examples/ring.rs`
- Hot reload: edit a `.glint` file, the running screensaver updates within 0.5 s; parse errors shown on screen
- Golden-image tests (port conformance), clippy clean, CI

## v0.3 — "astonishing" pass (in progress)
Look
- [x] Katana detail: visible ito wrap diamonds
- [ ] Katana: tsuba rim catch light, hamon glint as the blade rolls
- [x] Contact shadows / screen-space shadows for thin parts
- [ ] Better softbox model: GGX-energy-correct area light (LTC-lite) instead of the gaussian lobe. Tried GGX at the
  representative point with width-widened roughness: correct shape, but peaks far above the tuned gaussian on polished
  steel, so it needs a light-intensity unit change and a retune of every softbox preset
- [x] Depth of field (gather blur by CoC; camera `aperture`, `focus`)
- [x] Screen-space reflections (roughness-jittered, history fetch), `puddles` pattern
- [x] Temporal stability: variance clipping toward the box centre, motion-aware blend
- [x] Quadrant (2x2) mode with 2-colour fit per cell: sharper edges than half-block
- [x] Per-preset colour grade (`tint_shadows`, `tint_mids`, `tint_highlights`)

Content
- [x] `lava` (metaball lamp), `neon` (rainy street, reflections), `monolith` (fog, god rays),
      `clockwork` (spoked gears)
- [x] `koi` (pond, caustics)
- [x] Metaballs / SDF primitives rendered into the same G-buffer (hybrid raster + ray march)
- [x] GLB / glTF loader (geometry, node transforms)
- [x] glTF PBR factors as materials
- [x] PNG decoder (inflate, all colour types and filters) and the `image` pattern
- [x] glTF base-colour textures (PNG) with UVs through the rasteriser
- [x] Baseline JPEG decoder (glTF textures, `image` pattern)
- [x] glTF metallic-roughness and emissive textures
- [x] Normal maps (glTF `normalTexture`, tangents derived from UVs per triangle)
- [x] Progressive JPEG (spectral selection, successive approximation, restarts)

Engine
- [x] Row-band binning, parallel raster, visibility buffer (attributes resolved once per pixel)
- [ ] SIMD rasteriser (8-wide edge functions)
- [x] Persistent worker pool (no per-pass thread spawn)
- [ ] Cheaper pass hand-off. An empty pass costs ~40 us (condvar wake-ups; `tests/pool_overhead.rs`). A
  lock-free pool with cache-line-padded counters and spinning workers cut that to 4-8 us, but whole frames got
  3-40% slower (median of 6 interleaved runs): workers spinning through the serial stages steal the main
  thread's hyperthread sibling and power budget. Fusing passes is the better lever.
- [x] Volume pass at half resolution with depth-aware upsample
- [ ] Faster volume march. It is 4-5 ms of monolith's 7 ms lighting on one thread (168k steps a frame at
  240x70). Tried without measurable gain: hoisting directional phase and affine shadow-map coordinates out of
  the step loop, a polynomial exp for density and transmittance, the upsample's exp. Shadow taps cost only
  ~0.7 ms. Next: fewer steps where the density is flat (analytic integral below `volume_height`), or march
  in light space.
- [x] Frame budget governor per stage (drop AO samples before resolution)
- [x] Idle mode: when the image is converged and static, drop to 2 fps and send nothing

## v0.4 — real screensaver
- [ ] Idle detection (start after N minutes of no input) via `glint daemon`
- [ ] Windows `.scr` wrapper, macOS / Linux launch helpers, tmux `lock-command` (recipe in README)
- [x] Preset gallery page: `crates/glint-web` (C-ABI wasm, no bindgen) + `web/` canvas page. Runs locally;
      hosting it (GitHub Pages) is still to do.
- [x] `glint record` to GIF or asciicast

## v1.0 — Blood port
- [ ] Port module by module (math, glintfile, geo, scene, render, glyph, present), pure code first
- [ ] Platform layer: terminal size, raw mode, key input, time (the only OS-touching code)
- [ ] Match `tests/golden/*.ppm` within tolerance (spec: `tests/golden/README.md`), then benchmark against Rust
- [ ] Effect-typed plugin API: a third-party preset/plugin cannot touch Fs or Net
- [ ] Freeze `.glint` format v1
