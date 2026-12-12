# glint

Terminal screensavers with a real lighting engine. Soft area lights, shadows, ambient occlusion, one-bounce
global illumination, screen-space reflections, volumetric light, depth of field, temporal anti-aliasing, bloom
and filmic tonemapping, all on the CPU, drawn with half-blocks, quadrant blocks, braille dots, halftone or ASCII.
~850 KB binary, one dependency (crossterm). Loads OBJ and glTF models with PNG and JPEG textures.

<p align="center">
  <img src="docs/media/katana.gif" width="49%" alt="katana preset"> <img src="docs/media/neon.gif" width="49%" alt="neon preset">
  <img src="docs/media/koi.gif" width="49%" alt="koi preset"> <img src="docs/media/lava.gif" width="49%" alt="lava preset">
  <img src="docs/media/monolith.gif" width="49%" alt="monolith preset"> <img src="docs/media/planet.gif" width="49%" alt="planet preset">
  <img src="docs/media/clockwork.gif" width="49%" alt="clockwork preset"> <img src="docs/media/aurora.gif" width="49%" alt="aurora preset">
  <img src="docs/media/fireplace.gif" width="49%" alt="fireplace preset"> <img src="docs/media/orbs.gif" width="49%" alt="orbs preset">
</p>

Recorded with `glint record`, which draws the exact cells a terminal would show.

Built-in presets: `katana` (blade, glowing collar, embers), `neon` (sign over a wet street in the rain),
`koi` (fish circling over caustics in a sunlit pond), `lava` (metaballs in a glass lamp), `monolith` (beams
through fog among standing stones), `clockwork` (meshing spoked gears), `planet` (ringed gas giant, ring shadows, a passing moon), `aurora` (rippling curtains mirrored in a frozen lake), `fireplace` (a log fire simulated as a fluid,
lighting a room), `orbs`
(glossy spheres, GI colour bleed).

```
cargo install --git https://github.com/zAcherttp/glint glint-cli
# or from a clone: cargo install --path crates/glint-cli
glint                 # katana
glint orbs --stats
glint katana orbs --cycle 60
glint all             # every built-in, one minute each
glint list
```

Any key exits; with `--mouse`, so does moving the mouse.

Fast: a full 240x70-cell frame (240x140 lit pixels, every effect on) renders in 3-6 ms on a 6-core desktop
CPU, and the frame loop makes zero heap allocations once warm (a test asserts it for every preset).
Visibility-buffer raster in parallel row bands, half-resolution AO/GI/reflections with a bilateral upsample,
affine shadow lookups, and an ANSI encoder that sends only changed cells and reuses the current pen colours.
`glint bench PRESET` prints the per-stage timings.

## Real pixels

Terminals with a graphics protocol get the frame itself instead of glyphs: `glint neon --mode sixel` (Windows
Terminal 1.22+, WezTerm, foot, mlterm, xterm `-ti vt340`) or `--mode kitty` (kitty, WezTerm, Ghostty, Konsole).
Sixel frames use a palette fitted to each frame (median cut, 256 colours) and come out at 20-300 KB; kitty frames are
PNG (own deflate encoder, 5-45% of raw RGB) that the terminal scales to the window. `glint snap neon neon.six` writes one frame to `cat` later.

<p align="center"><img src="docs/media/neon-sixel.png" width="70%" alt="neon through sixel"></p>

## As a real screensaver

tmux, after 10 idle minutes (any key returns to your session):

```
set -g lock-after-time 600
set -g lock-command "glint katana neon aurora --cycle 120 --mouse"
```

zsh, when the prompt sits idle:

```
TMOUT=600
TRAPALRM() { glint katana neon --cycle 120 }
```

## Make your own

**No code:** `glint new mine` (or `glint new mine neon` to start from another preset), then run `glint presets/mine` and edit `presets/mine/mine.glint`. The running
screensaver reloads on every save. Format: [docs/PRESET_FORMAT.md](docs/PRESET_FORMAT.md). Scenes are built from
geometry builders (box, sphere, lathe, sweep, gear, ...) or models (`"ship.obj"`, or `"ship.glb"`, which keeps its glTF material colours).

**Code:** depend on the engine crate `glintfx` and implement `Saver`:

```rust
use glintfx::prelude::*;

struct Spin { scene: Scene, ring: usize }

impl Saver for Spin {
    fn scene(&self) -> &Scene { &self.scene }
    fn update(&mut self, t: f32, _dt: f32) {
        self.scene.nodes[self.ring].rot.base = v3(70.0, t * 25.0, 0.0);
    }
}
```

Full example: [crates/glint/examples/ring.rs](crates/glint/examples/ring.rs)
(`cargo run --release --example ring`).

## Commands
| | |
|---|---|
| `glint [PRESET...]` | run (built-in name, folder or `.glint` file) |
| `glint list` / `glint new NAME` | list / scaffold presets |
| `glint snap PRESET out.png --t 3` | render one frame to PNG (terminal preview + raw) or `.ans` |
| `glint record PRESET out.gif` | animated GIF of the terminal output (`--seconds`, `--fps`, `--cell` px) |
| `glint record PRESET out.cast` | asciinema recording of the real escape stream (`asciinema play out.cast`) |
| `glint bench PRESET` | per-stage timings |

Flags: `--mode half|quad|braille|halftone|ascii|shape|sixel|kitty`, `--color truecolor|256|16`, `--fps`, `--scale auto|0.3..1`,
`--size COLSxROWS`, `--stats`, `--cycle SECONDS`, `--time-scale X`, and `--set SECTION:KEY=VALUE` (repeatable) to
override any preset key without editing the file: `glint orbs --set render:ssr=1 --set "material gold:base=#20ff40"`.
`--mode shape` picks each ASCII character by the shape of the light in its cell, not only its brightness
(method from [Alex Harri's ASCII rendering article](https://alexharri.com/blog/ascii-rendering)):

<p align="center"><img src="docs/media/clockwork-shape.gif" width="70%" alt="clockwork in shape mode"></p>
 ASCII mode takes a character ramp: `glint aurora --mode ascii --set render:ramp=blocks` (also `short`, `long`, or
your own, darkest first: `--set 'render:ramp=" .oO@"'`).

The same presets with `--mode ascii`:

<p align="center">
  <img src="docs/media/katana-ascii.gif" width="49%" alt="katana in ASCII mode"> <img src="docs/media/neon-ascii.gif" width="49%" alt="neon in ASCII mode">
  <img src="docs/media/koi-ascii.gif" width="49%" alt="koi in ASCII mode"> <img src="docs/media/lava-ascii.gif" width="49%" alt="lava in ASCII mode">
  <img src="docs/media/monolith-ascii.gif" width="49%" alt="monolith in ASCII mode"> <img src="docs/media/planet-ascii.gif" width="49%" alt="planet in ASCII mode">
  <img src="docs/media/clockwork-ascii.gif" width="49%" alt="clockwork in ASCII mode"> <img src="docs/media/aurora-ascii.gif" width="49%" alt="aurora in ASCII mode">
  <img src="docs/media/fireplace-ascii.gif" width="49%" alt="fireplace in ASCII mode"> <img src="docs/media/orbs-ascii.gif" width="49%" alt="orbs in ASCII mode">
</p>

## In the browser

`web/` is a preset gallery: the same engine and cells, compiled to WebAssembly (no bindgen, ~360 KB) and drawn
on a canvas, with pickers for the glyph mode (including `shape`) and the ASCII ramp. `sh web/build.sh`, then
serve the folder (`python3 -m http.server -d web 8000`) and open http://localhost:8000. Single-threaded, a
160x45-cell frame takes about 20 ms.

## Docs
- [docs/ENGINE.md](docs/ENGINE.md): pipeline and design
- [docs/ROADMAP.md](docs/ROADMAP.md): what's next, including the port to Blood
- [tests/golden/README.md](tests/golden/README.md): the conformance suite a port must pass
- [docs/KATANA_LOOK.md](docs/KATANA_LOOK.md): how the first preset was built

MIT licensed.
