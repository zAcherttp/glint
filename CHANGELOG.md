# Changelog

## 0.1.0 (unreleased)
- `fireplace` preset and `[fire]` sections: a 3-D combustion solver (fuel, heat, soot, velocity; MacCormack
  advection, gas expansion, T⁴ cooling, vorticity confinement, warm-started pressure projection) drawn as a
  blackbody emission volume with heat shimmer, lighting the room without leaking through walls. `embers` pattern.
- `bricks` joints run along x + z, so courses wrap around corners instead of striping side faces.
- Engine (`glintfx`): CPU raster G-buffer, GGX, softbox/point/spot/directional lights, emissive proxies,
  shadow maps, SSAO, SSGI, TAA, particles, bloom, AgX/ACES, half-block/braille/halftone/ASCII output.
- `.glint` preset format with animation tracks, procedural patterns and geometry builders; hot reload.
- `glint record out.cast`: asciinema v2 recording of the real escape stream.
- glTF 2.0 loader (`.glb`, `.gltf` with external or base64 buffers), dependency-free.
- Pattern `bands` (axis or radial).
- Patterns `caustics` (animated, shadowed by the sun) and `spots`.
- Depth of field (camera `aperture`, `focus`; focuses on the target by default).
- Screen-space reflections (`ssr`), `bricks` and `puddles` patterns, particle streaks (`stretch`).
- Frame-budget governor halves AO/GI rays before it lowers the resolution.
- Baseline JPEG decoder (any subsampling, restart markers) for glTF textures and `image`.
- Browser gallery: `crates/glint-web` compiles the engine to wasm, `web/` draws its cells on a canvas.
- The engine (`--no-default-features`) builds and runs on wasm32-unknown-unknown; CI checks it.
- glTF metallic-roughness and emissive textures.
- glTF base-colour textures (PNG) with `TEXCOORD_0` UVs interpolated through the rasteriser.
- PNG textures: dependency-free inflate + PNG reader, `image("file.png", axis, scale)` pattern.
- `--set SECTION:KEY=VALUE` overrides any preset key from the command line (kept across hot reloads).
- `glint all` runs every built-in; several presets cycle every 60 s by default.
- Idle rate: a still image sends nothing and drops to 2 fps; keys still exit at once.
- Split-tone colour grade: `tint_shadows`, `tint_mids`, `tint_highlights`.
- glTF materials: PBR factors per primitive when the mesh section names no `material`.
- Screen-space contact shadows (`contact_shadows`), on in clockwork.
- Real-pixel modes: `sixel` (per-frame median-cut palette) and `kitty`; `snap x.six` / `x.kitty` writes one frame.
- Motion vectors: the rasteriser carries each pixel's last-frame position, so TAA reprojects moving meshes
  properly; `motion_blur` adds McGuire-style reconstruction-filter motion blur.
- Previews and GIFs draw every printable ASCII character from a built-in 5x7 bitmap font.
- `shape` mode: ASCII matched by glyph shape (six sampling circles per cell, coverage vectors measured from
  Cascadia Mono, directional and global contrast enhancement; flat cells fall back to the ramp), after Alex Harri's ASCII rendering article.
- ASCII ramps: `ramp = standard|short|long|blocks` or any quoted string; previews draw unknown glyphs as stipples.
- Lens effects: `streaks` (anamorphic), `flare` (ghosts), `chroma` (chromatic aberration); all off by default.
- DEFLATE encoder (hash-chain LZ77, dynamic Huffman): snapshot PNGs use filtered rows and real compression,
  kitty frames go out as PNG at 5-45% of the raw size.
- Presenter swaps block glyphs for their complements to reuse the current pen colours: 14-31% fewer bytes.
- Glyph stage runs every mode on the thread pool (quadrant 2.5 -> 0.6 ms at 240x70).
- Visibility-buffer raster: binned row bands on the thread pool, attributes resolved once per pixel; shadow
  maps rasterise in parallel bands too. Frames 12-40% faster (planet 6.5 -> 4.2 ms at 240x70).
- AO/GI and SSR traced at half resolution with a joint bilateral upsample; single-division GGX; point lights
  culled by range before any math; bloom and DoF reworked (parallel separable blur, tap tables). From the
  start of this pass: planet 6.7 -> 4.0 ms, orbs 8.1 -> 5.6, clockwork 6.8 -> 4.8 at 240x70.
- Shadow lookups through a precomputed affine map, volume phase without `powf` (monolith light 11.1 -> 7.3 ms
  single-threaded); TAA converts the frame to YCoCg once instead of nine times per pixel (3.0 -> 1.8 ms).
- Presenter writes SGR numbers from a digit table instead of `write!` (encode 0.91 -> 0.52 ms for koi);
  contact shadows and SSR step clip-space coordinates instead of re-projecting every sample.
- Zero heap allocations per steady-state frame (was 50-165 and up to 2 MB): reused scratch everywhere,
  `Scene::eval_into`, flat counting-sort binning, cached thread count (an env lookup per pass allocated).
  Asserted by `tests/alloc_count.rs` for every preset. End to end at 240x70 since this pass began:
  orbs 9.1 -> 4.8 ms, planet 6.1 -> 3.8, koi 7.1 -> 4.6, neon 7.1 -> 4.6, clockwork 8.4 -> 5.5.
- Terminal output on its own thread: rendering overlaps the terminal draining a frame (one frame queued at
  most). Value noise computes its shared corner hashes once (16 hash calls instead of 32, bit-identical).
- Point and spot lights shade with one division: GGX with the sphere-light widening written out (the
  renormalisation cancels), so lighting is 17-20% faster in lava, neon and orbs. Caustics reduce their
  arguments by whole periods and share sincos through angle addition (14 polynomial sincos for 24 libm calls).
  Half-res AO, GI and SSR trace in one pass; the sky fill runs inside the lighting pass.
- Caustics bake one period (96x96, wrap-around bilinear) per frame instead of iterating at every pixel:
  koi lighting 9.3 -> 5.4 ms on one thread. Directional and softbox GGX use the same unnormalised half vector.
- Fix: TAA read its history shifted by the current subpixel jitter, so the whole image wobbled by up to half a
  pixel every frame (visible as a shaky camera in the terminal) and edges smeared. With time frozen, pixels
  changing more than 4% a frame: koi 2.2% -> 0.04%, katana 1.4% -> 0.2%. Images are sharper; goldens re-blessed.
- `GLINT_THREADS` caps the worker threads. `glintfx::bvh`: binned-SAH BVH over world triangles (for ray queries).
- `--mouse`: exit on mouse movement or clicks as well as keys.
- Progressive JPEG (successive approximation, restart markers); a truncated file shows the scans it has.
- glTF normal maps (`normalTexture` with `scale`); tangents derived from UVs, applied in the G-buffer pass.
- `aurora` preset and the `curtain` emission pattern; sphere-light specular for soft point and spot lights.
- Braille mode fits two colours per cell, so colour fills the cell instead of dots on a flat background.
- Fix: narrow spot lights never reached full strength (penumbra was a fixed 0.05 in cosine).
- Signed-distance metaballs, thin glass (`transmission`), volumetric god rays, sky background, quad mode.
- Persistent worker pool; shadow maps cached while nothing moves.
- CLI (`glint`): run, list, new, snap, record (GIF), bench. Presets: katana, orbs, lava, monolith, clockwork, neon, koi, planet.
- ANSI round-trip test: the presenter's diffed escape stream, replayed in a tiny VT emulator, must match the cells.
- Golden-image conformance tests.
