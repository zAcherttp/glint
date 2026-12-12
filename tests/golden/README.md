# Golden frames: the conformance suite

Each `<preset>.ppm` is the engine's final display buffer (after tonemap, grade and post, before the glyph
stage) for `presets/<preset>/<preset>.glint`. A port of the engine, such as the planned Blood one,
conforms when it reproduces every file here within the tolerance below.

## How a frame is made

- Terminal size 80x24 cells, `scale = 1.0` forced. The internal resolution follows from the preset's mode,
  for example `half` gives 80x48 px.
- 30 frames are rendered at dt = 1/30 s, ending at t = 2.0 s (t = 2.0 - 29/30 ... 2.0), so TAA history, GI
  feedback and particles warm up exactly the same way.
- The renderer state starts fresh: no history, frame counter 0, particle RNG seeded with 12345. Per-pixel
  noise is a hash of the pixel index and frame number, so it does not depend on thread count.
- Pixel values are `round(v * 255)` of the clamped display colour, row-major RGB, top row first.

The reference code is `glintfx::render_offscreen` and `crates/glint/tests/golden.rs`.

## Tolerance

Over all channels of a frame:

- mean absolute difference at most 1.5 (of 255), and
- at most 1% of channels off by more than 24.

That leaves room for different float rounding (operation order, fused multiply-add, SIMD widths, `powf`/`exp`
implementations), but not for a missing or changed effect.

## Format

Binary PPM: `P6\n<w> <h>\n255\n` followed by w·h·3 bytes.

## Updating

After an intended visual change, run `GLINT_BLESS=1 cargo test --release -p glintfx --test golden` and commit
the changed files with the change that caused them. A failing run writes `<preset>.actual.ppm` next to the
golden; git ignores those files.
