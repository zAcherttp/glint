# glint

Terminal screensavers with a real lighting engine. Soft area lights, shadows, ambient occlusion, one-bounce
global illumination, temporal anti-aliasing, bloom and filmic tonemapping, all on the CPU, drawn with
half-blocks, braille dots or halftone. ~600 KB binary, one dependency.

```
cargo install --path crates/glint-cli
glint                 # katana
glint orbs --stats
glint katana orbs --cycle 60
```

Any key exits.

## Make your own

**No code:** `glint new mine`, then run `glint presets/mine` and edit `presets/mine/mine.glint`. The running
screensaver reloads on every save. Format: [docs/PRESET_FORMAT.md](docs/PRESET_FORMAT.md).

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
| `glint bench PRESET` | per-stage timings |

Flags: `--mode half|braille|halftone|ascii`, `--color truecolor|256|16`, `--fps`, `--scale auto|0.3..1`,
`--size COLSxROWS`, `--stats`, `--cycle SECONDS`, `--time-scale X`.

## Docs
- [docs/ENGINE.md](docs/ENGINE.md): pipeline and design
- [docs/ROADMAP.md](docs/ROADMAP.md): what's next, including the port to Blood
- [docs/KATANA_LOOK.md](docs/KATANA_LOOK.md): how the first preset was built

MIT licensed.
